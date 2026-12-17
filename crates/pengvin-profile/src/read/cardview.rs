use std::collections::HashMap;
use std::fmt::Write;

use pengvin_probe::facts::Command as Kind;
use serde_json::{Value, json};

use super::cause::{self, Causes, Owner};
use super::card::Pass;
use super::text::{ms, percent};
use super::{Quick, Recording};

#[derive(Clone, Debug, Default)]
pub struct Line {
    pub what: String,
    pub why: String,
    pub took: u64,
    pub count: u64,
    pub under: Vec<(String, u64)>,
    pub on: Vec<(String, u64, u64)>,
}

#[derive(Default)]
pub struct View {
    pub frames: u64,
    pub total: u64,
    pub told: bool,
    pub engines: Vec<(&'static str, u64)>,
    pub owners: Vec<(Owner, u64, u64)>,
    pub ours: Vec<Line>,
    pub asked: Vec<Line>,
    pub passes: Vec<Line>,
    pub shaders: Vec<Line>,
    pub library: Vec<Line>,
    pub untold: Vec<Line>,
}

type Key = (u8, u8, u8, u64, u64, u64);
type Shape = (u32, u32, u64, u32);

const ENGINES: [&str; 4] = ["graphics", "compute", "copy", "other"];
const COMPUTE: Shape = (u32::MAX, 1, 0, 0);
const OUTSIDE: Shape = (u32::MAX, 0, 0, 0);

#[derive(Default)]
struct Part {
    cells: Quick<Key, (u64, u64)>,
    passes: Quick<Shape, (u64, u64)>,
    frames: Quick<u64, ()>,
}

pub fn pass_shape(pass: &Pass) -> String {
    let colors: Vec<String> = (0..8).map(|at| (pass.colors >> (8 * at)) & 0xff).filter(|&format| format != 0).map(cause::dxgi_format).collect();
    let mut text = format!("{}x{}", pass.width, pass.height);
    let role = match (colors.len(), pass.depth != 0) {
        (0, true) => " depth only",
        (3.., true) => " geometry buffer",
        _ => "",
    };
    text.push_str(role);
    if !colors.is_empty() {
        let mut kinds: Vec<(String, usize)> = Vec::new();
        for color in colors {
            match kinds.iter_mut().find(|(known, _)| *known == color) {
                Some((_, count)) => *count += 1,
                None => kinds.push((color, 1)),
            }
        }
        let listed: Vec<String> = kinds.iter().map(|(name, count)| if *count > 1 { format!("{count} {name}") } else { name.clone() }).collect();
        text.push_str(&format!(" · color {}", listed.join(", ")));
    }
    if pass.depth != 0 {
        text.push_str(&format!(" · depth {}", cause::dxgi_format(u64::from(pass.depth))));
    }
    text
}

fn shape_label(shape: Shape) -> String {
    let (width, height, colors, depth) = shape;
    if shape == COMPUTE {
        return "compute, in no pass".to_owned();
    }
    if shape == OUTSIDE {
        return "draws in no pass".to_owned();
    }
    if width == 0 && height == 0 {
        return "a pass with no target".to_owned();
    }
    pass_shape(&Pass { list: 0, first: 0, end: 0, width, height, colors, depth })
}

#[derive(Default)]
struct Group {
    took: u64,
    count: u64,
    under: HashMap<String, u64>,
    on: HashMap<String, (u64, u64)>,
}

fn sorted(groups: HashMap<(String, String), Group>) -> Vec<Line> {
    let mut out: Vec<Line> = groups
        .into_iter()
        .map(|((what, why), group)| {
            let mut under: Vec<(String, u64)> = group.under.into_iter().collect();
            under.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let mut on: Vec<(String, u64, u64)> = group.on.into_iter().map(|(what, (took, count))| (what, took, count)).collect();
            on.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            Line { what, why, took: group.took, count: group.count, under, on }
        })
        .collect();
    out.sort_by(|a, b| b.took.cmp(&a.took).then_with(|| a.what.cmp(&b.what)).then_with(|| a.why.cmp(&b.why)));
    out
}

pub fn view(recording: &Recording, from: u64, to: u64, first: u64, last: u64) -> View {
    let card = recording.card();
    let causes = Causes::new(recording);
    let parts = card.fold(recording, from, to.saturating_add(1_000_000_000), Part::default, |part, command| {
        if command.frame < first || command.frame > last || command.isolated || recording.steady_stamps(command.frame) != Some(true) {
            return;
        }
        let owner = causes.owner(command);
        let kind = command.kind.map_or(255, |kind| kind as u8);
        let engine = ENGINES.iter().position(|engine| *engine == super::holds::family(card, command)).unwrap_or(3) as u8;
        let took = command.took();
        let key = match owner {
            Owner::Title if cause::shaded(command.kind) => (owner as u8, kind, engine, command.state, 0, 0),
            Owner::Title => (owner as u8, kind, engine, 0, command.origin >> pengvin_probe::facts::ORIGIN_ENTRY << pengvin_probe::facts::ORIGIN_ENTRY, command.detail),
            Owner::Library => (owner as u8, kind, engine, command.state, 0, 0),
            Owner::Ours | Owner::Unknown => (owner as u8, kind, engine, command.state, command.origin, command.detail),
        };
        let cell = part.cells.entry(key).or_default();
        *cell = (cell.0 + took, cell.1 + 1);
        if owner == Owner::Title && cause::shaded(command.kind) {
            let outside = if matches!(command.kind, Some(Kind::Dispatch | Kind::DispatchIndirect)) { COMPUTE } else { OUTSIDE };
            let shape = card.pass_of(command).map_or(outside, |(_, pass)| if pass.width == u32::MAX { (0, 0, 0, 0) } else { (pass.width, pass.height, pass.colors, pass.depth) });
            let cell = part.passes.entry(shape).or_default();
            *cell = (cell.0 + took, cell.1 + 1);
        }
        part.frames.insert(command.frame, ());
    });
    let mut cells: Quick<Key, (u64, u64)> = Quick::default();
    let mut shapes: Quick<Shape, (u64, u64)> = Quick::default();
    let mut frames: Quick<u64, ()> = Quick::default();
    for part in parts {
        for (key, (took, count)) in part.cells {
            let cell = cells.entry(key).or_default();
            *cell = (cell.0 + took, cell.1 + count);
        }
        for (shape, (took, count)) in part.passes {
            let cell = shapes.entry(shape).or_default();
            *cell = (cell.0 + took, cell.1 + count);
        }
        frames.extend(part.frames);
    }
    let mut out = View { frames: frames.len() as u64, told: causes.told(), ..View::default() };
    let mut owners: HashMap<Owner, (u64, u64)> = HashMap::new();
    let mut engines = [0u64; 4];
    let mut lines: [HashMap<(String, String), Group>; 5] = Default::default();
    for (&(owner, kind, engine, state, origin, detail), &(took, count)) in &cells {
        let owner = Owner::ALL[owner as usize];
        let command = super::card::Command {
            list: 0,
            isolated: false,
            index: 0,
            build: None,
            kind: Kind::from_value(u64::from(kind)),
            state,
            call: 0,
            began: 0,
            ended: 0,
            queue: 0,
            frame: 0,
            origin,
            detail,
        };
        out.total += took;
        engines[engine as usize] += took;
        let sum = owners.entry(owner).or_default();
        *sum = (sum.0 + took, sum.1 + count);
        let on = if engine == 0 { String::new() } else { format!(" on the {} engine", ENGINES[engine as usize]) };
        let name = if cause::shaded(command.kind) { causes.what(&command) } else { command.kind.map_or("?", |kind| kind.name()).to_owned() };
        let what = format!("{name}{on}");
        let (into, why) = match owner {
            Owner::Ours => (0, causes.site(&command).map(|site| format!("from {site}")).unwrap_or_default()),
            Owner::Title if cause::shaded(command.kind) => (2, String::new()),
            Owner::Title => (1, causes.entry(&command).map(|entry| format!("its {entry}")).unwrap_or_default()),
            Owner::Library => (3, String::new()),
            Owner::Unknown => (4, causes.site(&command).map(|site| format!("from {site}")).unwrap_or_default()),
        };
        let group = lines[into].entry((what, why)).or_default();
        group.took += took;
        group.count += count;
        if matches!(owner, Owner::Ours | Owner::Unknown) {
            let under = causes.entry(&command).unwrap_or_else(|| if causes.told() && origin != 0 { "no call of the title's".to_owned() } else { String::new() });
            if !under.is_empty() {
                *group.under.entry(under).or_default() += took;
            }
        }
        if let Some(detail) = cause::detail(command.kind, detail) {
            let found = group.on.entry(detail).or_default();
            *found = (found.0 + took, found.1 + count);
        }
    }
    let [ours, asked, shaders, library, untold] = lines.map(sorted);
    (out.ours, out.asked, out.shaders, out.library, out.untold) = (ours, asked, shaders, library, untold);
    let mut passes: HashMap<(String, String), Group> = HashMap::new();
    for (shape, (took, count)) in shapes {
        let group = passes.entry((shape_label(shape), String::new())).or_default();
        group.took += took;
        group.count += count;
    }
    out.passes = sorted(passes);
    out.owners = Owner::ALL.iter().filter_map(|&owner| owners.get(&owner).map(|&(took, count)| (owner, took, count))).collect();
    out.owners.sort_by_key(|&(_, took, _)| std::cmp::Reverse(took));
    out.engines = ENGINES.iter().copied().zip(engines).filter(|&(_, took)| took > 0).collect();
    out
}

fn table(out: &mut String, lines: &[Line], frames: u64, total: u64, limit: usize) {
    for line in lines.iter().take(limit) {
        let mut text = line.what.clone();
        if !line.why.is_empty() {
            let _ = write!(text, " · {}", line.why);
        }
        if !line.under.is_empty() {
            let under: Vec<String> = line.under.iter().filter(|(_, took)| *took * 10 >= line.took).take(3).map(|(entry, took)| if *took * 100 >= line.took * 95 { entry.clone() } else { format!("{entry} {}", percent(*took, line.took)) }).collect();
            let _ = write!(text, " · under the title's {}", under.join(", "));
        }
        if !line.on.is_empty() {
            let on: Vec<String> = line.on.iter().take(3).map(|(what, _, count)| format!("{what} ×{:.1}", *count as f64 / frames as f64)).collect();
            let more = if line.on.len() > 3 { format!("; {} more", line.on.len() - 3) } else { String::new() };
            let _ = write!(text, " · on: {}{more}", on.join("; "));
        }
        let _ = writeln!(out, "  {:>8} {:>6} {:>9.1}  {text}", ms(line.took / frames), percent(line.took, total), line.count as f64 / frames as f64);
    }
    if lines.len() > limit {
        let rest: u64 = lines[limit..].iter().map(|line| line.took).sum();
        let _ = writeln!(out, "  {:>8} {:>6} {:>9}  {} more", ms(rest / frames), percent(rest, total), "", lines.len() - limit);
    }
}

impl View {
    pub fn owner(&self, owner: Owner) -> u64 {
        self.owners.iter().find(|(known, ..)| *known == owner).map_or(0, |&(_, took, _)| took)
    }

    pub fn text(&self, limit: usize) -> String {
        let mut out = String::new();
        if self.frames == 0 {
            let _ = writeln!(out, "no stamped command of the card's in this stretch");
            return out;
        }
        let frames = self.frames;
        let engines: Vec<String> = self.engines.iter().map(|(engine, took)| format!("{engine} {}", ms(took / frames))).collect();
        let _ = writeln!(out, "the card's commands, {} ms a frame over {frames} stamped frames ({}), by whose they are", ms(self.total / frames), engines.join(" · "));
        let _ = writeln!(out, "  {:>8} {:>6} {:>9}", "ms/frame", "share", "cmds");
        for &(owner, took, count) in &self.owners {
            let _ = writeln!(out, "  {:>8} {:>6} {:>9.1}  {}", ms(took / frames), percent(took, self.total), count as f64 / frames as f64, owner.name());
        }
        if !self.told {
            let _ = writeln!(out, "  this recording's driver did not say who issued each command: clears, copies and flushes are not told apart");
        }
        let mut section = |title: &str, lines: &[Line], limit: usize| {
            if lines.is_empty() {
                return;
            }
            let _ = writeln!(out, "{title}");
            table(&mut out, lines, frames, self.total, limit);
        };
        section("what we add, by what the card does and where it comes from", &self.ours, limit);
        section("what the title asks for by name, besides its draws", &self.asked, limit.min(8));
        section("the title's draws and dispatches, by the targets they draw into", &self.passes, limit.min(10));
        section("the title's draws and dispatches, by shader", &self.shaders, limit.min(8));
        section("the upscaler's library", &self.library, 3);
        section("not told apart", &self.untold, limit.min(8));
        out
    }

    pub fn json(&self) -> Value {
        let frames = self.frames.max(1) as f64;
        let rows = |lines: &[Line]| -> Vec<Value> {
            lines
                .iter()
                .map(|line| {
                    json!({
                        "what": line.what,
                        "why": line.why,
                        "ms_a_frame": line.took as f64 / frames / 1e6,
                        "commands_a_frame": line.count as f64 / frames,
                        "under": line.under.iter().map(|(entry, took)| json!({"call": entry, "ms_a_frame": *took as f64 / frames / 1e6})).collect::<Vec<_>>(),
                        "on": line.on.iter().take(12).map(|(what, took, count)| json!({"what": what, "ms_a_frame": *took as f64 / frames / 1e6, "commands_a_frame": *count as f64 / frames})).collect::<Vec<_>>(),
                    })
                })
                .collect()
        };
        json!({
            "frames": self.frames,
            "ms_a_frame": self.total as f64 / frames / 1e6,
            "told": self.told,
            "engines": self.engines.iter().map(|(engine, took)| json!({"engine": engine, "ms_a_frame": *took as f64 / frames / 1e6})).collect::<Vec<_>>(),
            "owners": self.owners.iter().map(|&(owner, took, count)| json!({"owner": owner.short(), "ms_a_frame": took as f64 / frames / 1e6, "commands_a_frame": count as f64 / frames})).collect::<Vec<_>>(),
            "ours": rows(&self.ours),
            "asked": rows(&self.asked),
            "passes": rows(&self.passes),
            "shaders": rows(&self.shaders),
            "library": rows(&self.library),
            "untold": rows(&self.untold),
        })
    }
}
