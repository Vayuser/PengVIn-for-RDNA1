use std::fmt::Write;

use serde_json::{Value, json};

use super::cause::Owner;
use super::holds::{self, Holds};
use super::stretch::{self, Kind, Stretch};
use super::text::{joined, ms, percent, percentile};
use super::whose::Code;
use super::{FrameTime, Recording, cardview, context, entries, locks, memory};

pub struct Ask<'a> {
    pub frames: Option<(u64, u64)>,
    pub at: Option<&'a str>,
    pub limit: usize,
    pub json: bool,
}

pub fn chosen(recording: &Recording, frames: Option<(u64, u64)>, at: Option<&str>) -> Result<Stretch, String> {
    match (frames, at) {
        (Some(_), Some(_)) => Err("--frames and --at both say where: give one".to_owned()),
        (Some((first, last)), None) => stretch::of_frames(recording, first, last),
        (None, Some(name)) => stretch::named(recording, name),
        (None, None) => {
            let all = stretch::stretches(recording);
            let inside: Vec<&Stretch> = all.iter().filter(|stretch| stretch.kind != Kind::Before).collect();
            match (inside.first(), inside.last()) {
                (Some(first), Some(last)) if all.iter().any(|stretch| stretch.kind == Kind::Before) => Ok(Stretch {
                    name: "the route and what follows it".to_owned(),
                    stop: String::new(),
                    kind: Kind::Whole,
                    from: first.from,
                    to: last.to,
                    first: first.first,
                    last: last.last,
                    count: inside.iter().map(|stretch| stretch.count).sum(),
                }),
                (Some(only), _) => Ok((*only).clone()),
                _ => Err("no frame was recorded".to_owned()),
            }
        }
    }
}

pub fn frames_of(recording: &Recording, frames: Option<(u64, u64)>, at: Option<&str>) -> Result<Option<(u64, u64)>, String> {
    match (frames, at) {
        (None, None) => Ok(None),
        _ => chosen(recording, frames, at).map(|stretch| Some(stretch.frames())),
    }
}

struct Spread {
    count: usize,
    mean: u64,
    low: u64,
    mid: u64,
    high: u64,
}

fn spread(took: impl Iterator<Item = u64>) -> Spread {
    let mut took: Vec<u64> = took.collect();
    took.sort_unstable();
    Spread {
        count: took.len(),
        mean: took.iter().sum::<u64>().checked_div(took.len() as u64).unwrap_or(0),
        low: percentile(&took, 10),
        mid: percentile(&took, 50),
        high: percentile(&took, 90),
    }
}

fn stage_name(what: &str) -> &str {
    what.split(':').next().unwrap_or(what).trim_start_matches("the title's ")
}

struct Busy {
    name: String,
    by_frame: Vec<u64>,
}

fn busies(held: &Holds) -> Vec<Busy> {
    let mut out: Vec<Busy> = held.stages.iter().map(|stage| Busy { name: stage_name(&stage.what).to_owned(), by_frame: stage.by_frame.clone() }).collect();
    if let Some(card) = &held.card {
        out.push(Busy { name: "the card".to_owned(), by_frame: card.by_frame.clone() });
    }
    out
}

fn mean_over(busy: &Busy, inside: &[FrameTime], keep: impl Fn(&FrameTime) -> bool) -> Option<u64> {
    let picked: Vec<u64> = inside.iter().zip(&busy.by_frame).filter(|(frame, _)| keep(frame)).map(|(_, &busy)| busy).collect();
    (!picked.is_empty()).then(|| picked.iter().sum::<u64>() / picked.len() as u64)
}

fn stretches_text(recording: &Recording, held: &Holds, out: &mut String) -> Vec<Value> {
    let all = stretch::stretches(recording);
    let stages = busies(held);
    let mut rows = Vec::new();
    let _ = write!(out, "  {:>12} {:>6} {:>7} {:>13}", "frames", "count", "mean ms", "p10 to p90");
    for stage in &stages {
        let _ = write!(out, " {:>10}", stage.name.split(' ').next_back().unwrap_or(&stage.name));
    }
    let _ = writeln!(out, "  held by · where");
    for stretch in &all {
        let times = spread(recording.frames_in(stretch.from, stretch.to).iter().filter(|frame| !recording.is_deep(frame.frame)).map(|frame| frame.took));
        let _ = write!(
            out,
            "  {:>12} {:>6} {:>7} {:>13}",
            format!("{}..{}", stretch.first, stretch.last),
            times.count,
            ms(times.mean),
            format!("{} to {}", ms(times.low), ms(times.high))
        );
        let within = |frame: &FrameTime| frame.frame >= stretch.first && frame.frame <= stretch.last;
        let means: Vec<(String, Option<u64>)> = stages.iter().map(|stage| (stage.name.clone(), mean_over(stage, &held.inside, within))).collect();
        for (_, mean) in &means {
            let _ = write!(out, " {:>10}", mean.map_or_else(String::new, ms));
        }
        let known: Vec<(String, u64)> = means.iter().filter_map(|(name, mean)| mean.map(|mean| (name.clone(), mean))).collect();
        let holder = held_by(&known);
        let _ = writeln!(out, "  {}{}", if holder.is_empty() { String::new() } else { format!("{holder} · ") }, stretch.name);
        rows.push(json!({
            "where": stretch.name,
            "first": stretch.first,
            "last": stretch.last,
            "frames": times.count,
            "mean_ms": times.mean as f64 / 1e6,
            "p10_ms": times.low as f64 / 1e6,
            "p50_ms": times.mid as f64 / 1e6,
            "p90_ms": times.high as f64 / 1e6,
            "busy_ms": means.iter().filter_map(|(name, mean)| mean.map(|mean| (name.clone(), json!(mean as f64 / 1e6)))).collect::<serde_json::Map<String, Value>>(),
            "held_by": holders(&known),
        }));
    }
    rows
}

struct Side {
    frames: usize,
    frame: u64,
    busy: Vec<(String, u64)>,
}

fn side(held: &Holds, stages: &[Busy], keep: impl Fn(&FrameTime) -> bool) -> Option<Side> {
    let picked: Vec<u64> = held.inside.iter().filter(|frame| keep(frame)).map(|frame| frame.took).collect();
    if picked.is_empty() {
        return None;
    }
    let busy = stages.iter().filter_map(|stage| Some((stage.name.clone(), mean_over(stage, &held.inside, &keep)?))).collect();
    Some(Side { frames: picked.len(), frame: picked.iter().sum::<u64>() / picked.len() as u64, busy })
}

const TIED: u64 = 97;

fn holders(busy: &[(String, u64)]) -> Vec<&str> {
    let most = busy.iter().map(|(_, busy)| *busy).max().unwrap_or(0);
    busy.iter().filter(|(_, busy)| *busy * 100 >= most * TIED && most > 0).map(|(name, _)| name.as_str()).collect()
}

fn held_by(busy: &[(String, u64)]) -> String {
    match holders(busy).as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        many => format!("{}, tied", many.join(" and ")),
    }
}

fn spread_of(held: &Holds, keep: impl Fn(&FrameTime) -> bool) -> f64 {
    let mut blocks: Vec<(u64, u64)> = Vec::new();
    let mut last: Option<u64> = None;
    for frame in held.inside.iter().filter(|frame| keep(frame)) {
        match (last, blocks.last_mut()) {
            (Some(before), Some(block)) if frame.frame == before + 1 => *block = (block.0 + frame.took, block.1 + 1),
            _ => blocks.push((frame.took, 1)),
        }
        last = Some(frame.frame);
    }
    let means: Vec<f64> = blocks.iter().filter(|block| block.1 >= 8).map(|&(took, count)| took as f64 / count as f64).collect();
    if means.len() < 2 {
        return 0.0;
    }
    let mean = means.iter().sum::<f64>() / means.len() as f64;
    let variance = means.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / (means.len() - 1) as f64;
    variance / means.len() as f64
}

fn cost_text(recording: &Recording, held: &Holds, out: &mut String) -> Value {
    let stages = busies(held);
    let stamped = side(held, &stages, |frame| recording.stamped(frame.frame) == Some(true) && !recording.is_deep(frame.frame));
    let bare = side(held, &stages, |frame| recording.stamped(frame.frame) == Some(false) && !recording.is_deep(frame.frame));
    let frames = held.frames.max(1) as u64;
    let mut value = json!({});
    match (&stamped, &bare) {
        (Some(stamped), Some(bare)) => {
            let _ = writeln!(out, "the card's stamps: frames ran in turns with and without them, so the two sides are the same scene");
            let _ = write!(out, "  {:>16} {:>7} {:>8}", "", "frames", "frame ms");
            for (name, _) in &stamped.busy {
                let _ = write!(out, " {:>10}", name.split(' ').next_back().unwrap_or(name));
            }
            let _ = writeln!(out, "  held by");
            for (label, side) in [("with stamps", stamped), ("without", bare)] {
                let _ = write!(out, "  {:>16} {:>7} {:>8}", label, side.frames, ms(side.frame));
                for (_, busy) in &side.busy {
                    let _ = write!(out, " {:>10}", ms(*busy));
                }
                let _ = writeln!(out, "  {}", held_by(&side.busy));
            }
            let adds = stamped.frame as i64 - bare.frame as i64;
            let unsure = (spread_of(held, |frame| recording.stamped(frame.frame) == Some(true)) + spread_of(held, |frame| recording.stamped(frame.frame) == Some(false))).sqrt() * 2.0;
            let (with, without) = (holders(&stamped.busy), holders(&bare.busy));
            let same = with.iter().any(|name| without.contains(name));
            let _ = writeln!(
                out,
                "  the stamps {} {} ms a frame, give or take {}; {}",
                if adds >= 0 { "add" } else { "take off" },
                ms(adds.unsigned_abs()),
                ms(unsure as u64),
                if same { "the frame is held by the same stage with and without them" } else { "THE STAGE THAT HOLDS THE FRAME CHANGES WITH THEM: trust the side without" }
            );
            let each = |side: &Side| json!({"frames": side.frames, "frame_ms": side.frame as f64 / 1e6, "busy_ms": side.busy.iter().map(|(name, busy)| (name.clone(), json!(*busy as f64 / 1e6))).collect::<serde_json::Map<String, Value>>(), "held_by": holders(&side.busy)});
            value["stamps"] = json!({"with": each(stamped), "without": each(bare), "add_ms": adds as f64 / 1e6, "give_or_take_ms": unsure / 1e6, "same_holder": same});
        }
        _ => {
            let _ = writeln!(out, "the card's stamps: every frame here ran with them, so what they cost is not told; --set profiling.bare_every=60 runs every other 60 frames without");
        }
    }
    let mut probes = Vec::new();
    for stage in &held.stages {
        let own: u64 = stage.code.iter().filter(|(code, _)| *code == Code::Profiler).map(|(_, took)| took).sum();
        if own > 0 {
            probes.push((stage_name(&stage.what).to_owned(), own));
        }
    }
    if !probes.is_empty() {
        let listed: Vec<String> = probes.iter().map(|(name, took)| format!("{name} {}", ms(took / frames))).collect();
        let _ = writeln!(out, "the probes' own code on each stage's path, ms a frame: {}", listed.join(" · "));
        value["probes_ms_a_frame"] = probes.iter().map(|(name, took)| (name.clone(), json!(*took as f64 / frames as f64 / 1e6))).collect::<serde_json::Map<String, Value>>().into();
    }
    let lost = recording.fact("lost_events");
    let _ = writeln!(
        out,
        "sampling: {} samples a second of each thread{}; a sample interrupts its thread, and that cost is in every number above, on every stage alike",
        recording.meta.get("sample_hz").map_or("?", String::as_str),
        if lost > 0 { format!(" · {lost} probe events lost") } else { String::new() }
    );
    value
}

struct Bound {
    name: String,
    busy: u64,
    floor: u64,
}

fn fixes_text(held: &Holds, card: &cardview::View, touched: &memory::View, limit: usize, out: &mut String) -> Value {
    let frames = held.frames.max(1) as u64;
    let per = |took: u64| took / frames;
    let mut bounds: Vec<Bound> = Vec::new();
    let mut blocks: Vec<(String, u64, Vec<(u64, String)>)> = Vec::new();
    for stage in &held.stages {
        let name = stage_name(&stage.what).to_owned();
        let code = |wanted: Code| stage.code.iter().find(|(code, _)| *code == wanted).map_or(0, |&(_, took)| took);
        let mut rows: Vec<(u64, String)> = Vec::new();
        let title = code(Code::Title);
        rows.push((title, "the title's own code".to_owned()));
        for (part, took) in &stage.parts {
            if part == "waiting for a cpu" {
                rows.push((*took, "its threads ready and waiting for a cpu: the scheduler, and what else runs on their cpus".to_owned()));
            } else if let Some(what) = part.strip_prefix("blocked in ") {
                rows.push((*took, format!("blocked in the kernel: {what}")));
            }
        }
        for wanted in [Code::Injected, Code::Runtime, Code::Driver, Code::Kernel, Code::Libs, Code::Profiler] {
            let took = code(wanted);
            if took == 0 {
                continue;
            }
            let index = Code::ALL.iter().position(|known| *known == wanted).unwrap_or(0);
            let mut under: Vec<(&str, u64)> = stage.entries.iter().map(|entry| (entry.name.as_str(), entry.code[index])).filter(|&(_, part)| part * 20 >= took).collect();
            under.sort_by_key(|&(_, part)| std::cmp::Reverse(part));
            let listed: Vec<String> = under.iter().take(5).map(|(name, part)| format!("{name} {}", ms(per(*part)))).collect();
            let what = match wanted {
                Code::Injected => "our stubs in the title's code",
                Code::Runtime => "our runtime",
                Code::Driver => "the card's driver",
                Code::Kernel => "the kernel",
                Code::Libs => "libraries",
                _ => "the profiler's probes",
            };
            rows.push((took, if listed.is_empty() { what.to_owned() } else { format!("{what}, under: {}", joined(&listed, 5)) }));
        }
        let cpu = touched.cpu_of(Code::Title).max(1);
        let [locks, card_loads, card_stores, ram_misses] = touched.waited_by(Code::Title).map(|held| (u128::from(title) * u128::from(held) / u128::from(cpu)) as u64);
        let ours = locks + card_loads + card_stores;
        if ours * 200 >= stage.busy {
            rows.push((ours, format!("of the title's own code, held at instructions that wait on what we place: loads from card memory {} · stores to it {} · locked instructions {}", ms(per(card_loads)), ms(per(card_stores)), ms(per(locks)))));
        }
        if ram_misses * 200 >= stage.busy {
            rows.push((ram_misses, "of the title's own code, held at loads that leave the L2 in ram".to_owned()));
        }
        rows.sort_by_key(|(took, _)| std::cmp::Reverse(*took));
        bounds.push(Bound { name: name.clone(), busy: stage.busy, floor: title });
        blocks.push((name, stage.busy, rows));
    }
    if let Some(stage) = &held.card {
        let stamped = stage.stamped.max(1);
        let scaled = |took: u64| (u128::from(took) * u128::from(stage.busy) / u128::from(stamped)) as u64;
        let owner = |wanted: Owner| stage.owners.iter().find(|(name, _)| name == wanted.name()).map_or(0, |&(_, took)| scaled(took));
        let between = stage.owners.iter().find(|(name, _)| name == "between its commands").map_or(0, |&(_, took)| scaled(took));
        let mut rows: Vec<(u64, String)> = Vec::new();
        rows.push((owner(Owner::Title), "the title's own work".to_owned()));
        if owner(Owner::Library) > 0 {
            rows.push((owner(Owner::Library), "the upscaler's library: the price of the upscaler the settings pick".to_owned()));
        }
        if between > 0 {
            rows.push((between, "between its commands: the engine busy with no command of ours stamped as running".to_owned()));
        }
        if owner(Owner::Unknown) > 0 {
            rows.push((owner(Owner::Unknown), "not told apart".to_owned()));
        }
        let ours = owner(Owner::Ours);
        if ours > 0 && card.frames > 0 {
            let whole: u64 = card.ours.iter().map(|line| line.took).sum::<u64>().max(1);
            for line in card.ours.iter().take(limit.min(8)) {
                let took = (u128::from(ours) * u128::from(line.took) / u128::from(whole)) as u64;
                let why = if line.why.is_empty() { String::new() } else { format!(" · {}", line.why) };
                let under = line.under.first().map_or_else(String::new, |(entry, _)| format!(" · under the title's {entry}"));
                rows.push((took, format!("ours: {} ×{:.0}{why}{under}", line.what, line.count as f64 / card.frames as f64)));
            }
            let rest: u64 = card.ours.iter().skip(limit.min(8)).map(|line| line.took).sum();
            if rest > 0 {
                rows.push(((u128::from(ours) * u128::from(rest) / u128::from(whole)) as u64, format!("ours: {} more kinds of command", card.ours.len().saturating_sub(limit.min(8)))));
            }
        }
        rows.sort_by_key(|(took, _)| std::cmp::Reverse(*took));
        bounds.push(Bound { name: "the card".to_owned(), busy: stage.busy, floor: owner(Owner::Title) + owner(Owner::Library) });
        blocks.push(("the card".to_owned(), stage.busy, rows));
    }
    let mut order: Vec<usize> = (0..bounds.len()).collect();
    order.sort_by_key(|&at| std::cmp::Reverse(bounds[at].busy));
    let listed: Vec<String> = order.iter().map(|&at| format!("{} {}", bounds[at].name, ms(per(bounds[at].busy)))).collect();
    let _ = writeln!(out, "the frame takes {} ms and no less than its busiest stage: {}", ms(per(held.length)), listed.join(" · "));
    let _ = writeln!(out, "a fix gives the frame back what it takes off the busiest stage, down to the next one; past that, each stage above the mark has to come down");
    let _ = write!(out, "  {:>28}", "to take off the frame");
    for &at in &order {
        let _ = write!(out, " {:>16}", bounds[at].name);
    }
    let _ = writeln!(out);
    let most = order.first().map_or(0, |&at| bounds[at].busy);
    for wanted in [1u64, 2, 4, 6] {
        let mark = most.saturating_sub(wanted * 1_000_000 * frames);
        let _ = write!(out, "  {:>25} ms", wanted);
        for &at in &order {
            let down = bounds[at].busy.saturating_sub(mark);
            let short = bounds[at].busy.saturating_sub(bounds[at].floor) < down;
            let _ = write!(out, " {:>16}", if down == 0 { "-".to_owned() } else if short { format!("{} (has {})", ms(per(down)), ms(per(bounds[at].busy.saturating_sub(bounds[at].floor)))) } else { ms(per(down)) });
        }
        let _ = writeln!(out);
    }
    let _ = writeln!(out, "  each cell: what that stage has to lose; (has N): more than the N ms on it that are not the title's own");
    let mut value = Vec::new();
    for (rank, &at) in order.iter().enumerate() {
        let (name, busy, rows) = &blocks[at];
        let next = order.get(rank + 1).map(|&next| bounds[next].busy);
        let head = match (rank, next) {
            (0, Some(next)) => format!("holds the frame, {} ms above {}", ms(per(busy.saturating_sub(next))), bounds[order[1]].name),
            (0, None) => "holds the frame".to_owned(),
            _ => format!("{} ms under {}", ms(per(bounds[order[0]].busy.saturating_sub(*busy))), bounds[order[0]].name),
        };
        let _ = writeln!(out, "{name} · {} ms busy a frame · {head}", ms(per(*busy)));
        for (took, what) in rows.iter().filter(|(took, _)| *took * 200 >= *busy) {
            let _ = writeln!(out, "  {:>8} {:>6}  {what}", ms(per(*took)), percent(*took, *busy));
        }
        value.push(json!({
            "stage": name,
            "busy_ms_a_frame": per(*busy) as f64 / 1e6,
            "holds": rank == 0,
            "parts": rows.iter().map(|(took, what)| json!({"what": what, "ms_a_frame": per(*took) as f64 / 1e6})).collect::<Vec<_>>(),
        }));
    }
    let floors: Vec<String> = order.iter().map(|&at| format!("{} {}", bounds[at].name, ms(per(bounds[at].floor)))).collect();
    let least = bounds.iter().max_by_key(|bound| bound.floor);
    if let Some(least) = least {
        let _ = writeln!(
            out,
            "with nothing of ours left on any stage: {} · the frame would be held by {} at {} ms, {} less than now",
            floors.join(" · "),
            least.name,
            ms(per(least.floor)),
            ms(per(held.length.saturating_sub(least.floor)))
        );
    }
    json!({
        "frame_ms": per(held.length) as f64 / 1e6,
        "stages": value,
        "floor_without_ours": least.map(|least| json!({"held_by": least.name, "ms_a_frame": per(least.floor) as f64 / 1e6})),
    })
}

pub fn picture(recording: &Recording, ask: &Ask<'_>) -> Result<String, String> {
    let stretch = chosen(recording, ask.frames, ask.at)?;
    let inside = recording.frames_in(stretch.from, stretch.to);
    let (Some(first), Some(last)) = (inside.first(), inside.last()) else {
        return Err("no frame here".to_owned());
    };
    let roles = holds::roles(recording, first.frame, last.frame);
    let (held, card, called, locked, touched) = std::thread::scope(|scope| {
        let held = scope.spawn(|| holds::over(recording, inside));
        let card = scope.spawn(|| cardview::view(recording, stretch.from, stretch.to, stretch.first, stretch.last));
        let called = scope.spawn(|| entries::view(recording, inside, &roles));
        let locked = scope.spawn(|| locks::view(recording, inside, &roles));
        let touched = scope.spawn(|| memory::view(recording, inside));
        (held.join(), card.join(), called.join(), locked.join(), touched.join())
    });
    let gone = |_| "a part of the picture did not finish".to_owned();
    let (held, card, called, locked, touched) = (held.map_err(gone)??, card.map_err(gone)?, called.map_err(gone)?, locked.map_err(gone)?, touched.map_err(gone)?);
    let mut out = String::new();
    out.push_str(&context::header(recording));
    let _ = writeln!(out, "\n[1] where the run went: each stretch's frames, and how long each stage is busy in a frame of it, in ms");
    let stretches = stretches_text(recording, &held, &mut out);
    let _ = writeln!(out, "\n[2] what holds the frame · {} · frames {}..{} · {} ms a frame", stretch.name, stretch.first, stretch.last, ms(held.length / held.frames.max(1) as u64));
    holds::text(&held, &mut out);
    let _ = writeln!(out, "\n[3] the card");
    out.push_str(&card.text(ask.limit));
    let _ = writeln!(out, "\n[4] the cpu, call by call");
    out.push_str(&called.text(ask.limit));
    out.push_str(&locked.text(ask.limit.min(12)));
    let _ = writeln!(out, "\n[5] memory");
    out.push_str(&touched.text(ask.limit.min(14)));
    let _ = writeln!(out, "\n[6] what the profiler itself costs");
    let cost = cost_text(recording, &held, &mut out);
    let _ = writeln!(out, "\n[7] what each fix would give back");
    let fixes = fixes_text(&held, &card, &touched, ask.limit, &mut out);
    if ask.json {
        let value = json!({
            "run": recording.meta.get("run"),
            "context": context::context(recording),
            "where": {"name": stretch.name, "first": stretch.first, "last": stretch.last, "frames": held.frames},
            "stretches": stretches,
            "holds": holds::json(&held),
            "card": card.json(),
            "calls": called.json(),
            "locks": locked.json(),
            "memory": touched.json(),
            "profiler": cost,
            "fixes": fixes,
        });
        return Ok(format!("{value}\n"));
    }
    Ok(out)
}

pub enum Part {
    Card,
    Calls,
    Locks,
    Memory,
}

pub fn part(recording: &Recording, which: Part, ask: &Ask<'_>) -> Result<String, String> {
    let stretch = chosen(recording, ask.frames, ask.at)?;
    let inside = recording.frames_in(stretch.from, stretch.to);
    let (Some(first), Some(last)) = (inside.first(), inside.last()) else {
        return Err("no frame here".to_owned());
    };
    let roles = || holds::roles(recording, first.frame, last.frame);
    let head = format!("{} · frames {}..{}\n", stretch.name, stretch.first, stretch.last);
    let (text, value) = match which {
        Part::Card => {
            let view = cardview::view(recording, stretch.from, stretch.to, stretch.first, stretch.last);
            (view.text(ask.limit), view.json())
        }
        Part::Calls => {
            let view = entries::view(recording, inside, &roles());
            (view.text(ask.limit), view.json())
        }
        Part::Locks => {
            let view = locks::view(recording, inside, &roles());
            (view.text(ask.limit), view.json())
        }
        Part::Memory => {
            let view = memory::view(recording, inside);
            (view.text(ask.limit), view.json())
        }
    };
    Ok(if ask.json { format!("{value}\n") } else { format!("{head}{text}") })
}
