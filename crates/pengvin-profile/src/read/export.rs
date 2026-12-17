use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Write};

use super::{LOOK_BACK, Recording, Symbols, What};
use crate::schema::{self, SWITCH_IN, SWITCH_PREEMPTED};

const SEQUENCE: u64 = 1;
const TITLE: u64 = 1;
const CLEARED: u64 = 1;
const NEEDS_STATE: u64 = 2;
const SLICE_BEGIN: u64 = 1;
const SLICE_END: u64 = 2;
const INSTANT: u64 = 3;
const COUNTER: u64 = 4;
const THREADS: u64 = 1000;
const CARD: u64 = 100;
const FRAMES: u64 = 2;
const SYSTEM: u64 = 200_000;
const GAUGES: u64 = 300_000;
const PRESENT_FLOW: u64 = 1 << 40;
const SUBMIT_FLOW: u64 = 1 << 41;
const BUNDLE: usize = 4096;
const PRIORITY: u64 = 120;
const RUNNABLE: u64 = 0;
const SLEEPING: u64 = 1;

#[derive(Default)]
struct Message(Vec<u8>);

impl Message {
    fn varint(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.0.push(value as u8 | 0x80);
            value >>= 7;
        }
        self.0.push(value as u8);
    }

    fn number(&mut self, field: u32, value: u64) -> &mut Self {
        self.varint(u64::from(field) << 3);
        self.varint(value);
        self
    }

    fn fixed(&mut self, field: u32, value: u64) -> &mut Self {
        self.varint(u64::from(field) << 3 | 1);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    fn bytes(&mut self, field: u32, value: &[u8]) -> &mut Self {
        self.varint(u64::from(field) << 3 | 2);
        self.varint(value.len() as u64);
        self.0.extend_from_slice(value);
        self
    }

    fn text(&mut self, field: u32, value: &str) -> &mut Self {
        self.bytes(field, value.as_bytes())
    }

    fn nested(&mut self, field: u32, fill: impl FnOnce(&mut Message)) -> &mut Self {
        let mut inner = Message::default();
        fill(&mut inner);
        self.bytes(field, &inner.0)
    }
}

pub struct Exported {
    pub bytes: u64,
    pub slices: u64,
    pub samples: u64,
    pub switches: u64,
}

struct Trace<'a> {
    out: &'a mut dyn Write,
    names: HashMap<String, u64>,
    done: Exported,
    first: bool,
}

impl Trace<'_> {
    fn packet(&mut self, fill: impl FnOnce(&mut Message)) -> io::Result<()> {
        let mut packet = Message::default();
        fill(&mut packet);
        let mut framed = Message::default();
        framed.bytes(1, &packet.0);
        self.done.bytes += framed.0.len() as u64;
        self.out.write_all(&framed.0)
    }

    fn sequenced(&mut self, at: u64, fill: impl FnOnce(&mut Message)) -> io::Result<()> {
        let flags = if std::mem::take(&mut self.first) { CLEARED | NEEDS_STATE } else { NEEDS_STATE };
        self.packet(|packet| {
            packet.number(8, at).number(10, SEQUENCE).number(13, flags);
            fill(packet);
        })
    }

    fn track(&mut self, uuid: u64, parent: Option<u64>, name: &str, more: impl FnOnce(&mut Message)) -> io::Result<()> {
        self.packet(|packet| {
            packet.nested(60, |track| {
                track.number(1, uuid).text(2, name);
                if let Some(parent) = parent {
                    track.number(5, parent);
                }
                more(track);
            });
        })
    }

    fn event(&mut self, at: u64, kind: u64, track: u64, name: Option<&str>, more: impl FnOnce(&mut Message)) -> io::Result<()> {
        let mut fresh = None;
        let name = name.map(|name| match self.names.get(name) {
            Some(&iid) => iid,
            None => {
                let iid = self.names.len() as u64 + 1;
                self.names.insert(name.to_owned(), iid);
                fresh = Some((iid, name.to_owned()));
                iid
            }
        });
        self.done.slices += u64::from(kind == SLICE_BEGIN);
        self.sequenced(at, |packet| {
            if let Some((iid, name)) = &fresh {
                packet.nested(12, |interned| {
                    interned.nested(2, |entry| {
                        entry.number(1, *iid).text(2, name);
                    });
                });
            }
            packet.nested(11, |event| {
                event.number(9, kind).number(11, track);
                if let Some(name) = name {
                    event.number(10, name);
                }
                more(event);
            });
        })
    }

    fn slice(&mut self, from: u64, to: u64, track: u64, name: &str, more: impl FnOnce(&mut Message)) -> io::Result<()> {
        self.event(from, SLICE_BEGIN, track, Some(name), more)?;
        self.event(to.max(from), SLICE_END, track, None, |_| {})
    }
}

fn annotation(event: &mut Message, name: &str, value: u64) {
    event.nested(4, |note| {
        note.text(10, name).number(3, value);
    });
}

pub fn perfetto(recording: &Recording, range: Option<(u64, u64)>, out: &mut dyn Write) -> io::Result<Exported> {
    let (from, to) = range.unwrap_or((0, u64::MAX));
    let symbols = recording.symbols();
    let mut trace = Trace {
        out,
        names: HashMap::new(),
        done: Exported { bytes: 0, slices: 0, samples: 0, switches: 0 },
        first: true,
    };
    let pid = recording.threads.iter().map(|thread| thread.tid).filter(|&tid| tid != 0).min().unwrap_or(1);
    trace.track(TITLE, None, "title", |track| {
        track.nested(3, |process| {
            process.number(1, pid).text(6, "the title");
        });
    })?;
    for (stream, thread) in recording.threads.iter().enumerate().filter(|(_, thread)| thread.tid != 0) {
        let name = recording.thread(stream as u32);
        trace.track(THREADS + stream as u64, None, &name, |track| {
            track.nested(4, |described| {
                described.number(1, pid).number(2, thread.tid).text(5, &name);
            });
        })?;
    }
    trace.track(FRAMES, None, "frames", |_| {})?;
    for frame in recording.frames.iter().filter(|frame| frame.at + frame.took > from && frame.at < to) {
        trace.slice(frame.at.max(from), (frame.at + frame.took).min(to), FRAMES, &format!("frame {}", frame.frame), |_| {})?;
    }
    events(recording, &mut trace, from, to)?;
    card(recording, &mut trace, from, to)?;
    scheduling(recording, &mut trace, from, to)?;
    samples(recording, symbols, &mut trace, pid, from, to)?;
    system(recording, &mut trace, from, to)?;
    Ok(trace.done)
}

enum Before {
    Span(u32, Option<u64>),
    Whole(String, u64, Option<String>),
}

#[derive(Default)]
struct Stream {
    before: Vec<Before>,
    open: u32,
    seen: bool,
    entered: bool,
}

fn span(trace: &mut Trace<'_>, recording: &Recording, at: u64, track: u64, site: u32, arg: Option<u64>) -> io::Result<()> {
    trace.event(at, SLICE_BEGIN, track, Some(recording.site(site)), |slice| {
        if let Some(arg) = arg {
            annotation(slice, "value", arg);
        }
    })
}

fn whole(trace: &mut Trace<'_>, from: u64, to: u64, track: u64, name: &str, held: Option<&str>) -> io::Result<()> {
    trace.slice(from, to, track, name, |slice| {
        if let Some(held) = held {
            slice.nested(4, |note| {
                note.text(10, "held by").text(6, held);
            });
        }
    })
}

fn enter(trace: &mut Trace<'_>, recording: &Recording, stream: &mut Stream, track: u64, from: u64, to: u64) -> io::Result<()> {
    stream.entered = true;
    for before in stream.before.drain(..) {
        match before {
            Before::Span(site, arg) => {
                span(trace, recording, from, track, site, arg)?;
                stream.open += 1;
            }
            Before::Whole(name, end, held) => whole(trace, from, end.min(to), track, &name, held.as_deref())?,
        }
    }
    Ok(())
}

fn card(recording: &Recording, trace: &mut Trace<'_>, from: u64, to: u64) -> io::Result<()> {
    let card = recording.card();
    let mut queues: BTreeMap<u64, u64> = BTreeMap::new();
    let mut open: HashMap<u64, (u64, u64)> = HashMap::new();
    let mut failed: Option<io::Error> = None;
    let mut names = super::gpu::Groups::new(recording, super::gpu::By::Shader);
    card.commands(recording, from, to, |command| {
        if failed.is_some() {
            return;
        }
        let mut write = || -> io::Result<()> {
            let next = CARD + 1 + queues.len() as u64;
            let track = match queues.get(&command.queue) {
                Some(&track) => track,
                None => {
                    queues.insert(command.queue, next);
                    let name = card.queues.get(&command.queue).map_or_else(|| "card".to_owned(), |queue| format!("card, {queue}"));
                    trace.track(next, Some(FRAMES), &name, |_| {})?;
                    next
                }
            };
            match open.get_mut(&track) {
                Some((list, ended)) if *list == command.list => *ended = (*ended).max(command.ended),
                _ => {
                    if let Some((_, ended)) = open.remove(&track) {
                        trace.event(ended.min(to), SLICE_END, track, None, |_| {})?;
                    }
                    trace.event(command.began.max(from), SLICE_BEGIN, track, Some("command buffer"), |slice| {
                        slice.fixed(48, SUBMIT_FLOW | command.list);
                        annotation(slice, "frame", command.frame);
                    })?;
                    open.insert(track, (command.list, command.ended));
                }
            }
            let name = names.of(command) as usize;
            trace.slice(command.began.max(from), command.ended.min(to), track, &names.labels[name], |slice| {
                annotation(slice, "call", u64::from(command.call));
                annotation(slice, "index", u64::from(command.index));
            })
        };
        if let Err(why) = write() {
            failed = Some(why);
        }
    });
    if let Some(why) = failed {
        return Err(why);
    }
    for (track, (_, ended)) in open {
        trace.event(ended.min(to), SLICE_END, track, None, |_| {})?;
    }
    if let (Some(rows), Some(def)) = (recording.table("submits", from, to), recording.facts.get("submits")) {
        let _ = def;
        for i in 0..rows.len() {
            let track = THREADS + u64::from(rows.stream[i]);
            trace.event(rows.t[i], INSTANT, track, Some("submit"), |mark| {
                for &list in rows.list(i) {
                    mark.fixed(47, SUBMIT_FLOW | list);
                }
            })?;
        }
    }
    if let (Some(rows), Some(def)) = (recording.table("presents", from, to), recording.facts.get("presents")) {
        let (Some(id), Some(step)) = (def.field("id"), def.field("step")) else {
            return Ok(());
        };
        for i in 0..rows.len() {
            let (id, step) = (rows.columns[id][i], rows.columns[step][i]);
            let step = pengvin_probe::facts::PresentStep::from_value(step);
            let name = step.map_or("present", |step| step.name());
            trace.event(rows.t[i], INSTANT, THREADS + u64::from(rows.stream[i]), Some(name), |mark| {
                if step == Some(pengvin_probe::facts::PresentStep::Handed) && id != 0 {
                    mark.fixed(47, PRESENT_FLOW | id);
                }
                if step.and_then(|step| step.outcome()).is_some() && id != 0 {
                    mark.fixed(48, PRESENT_FLOW | id);
                    if step == Some(pengvin_probe::facts::PresentStep::Shown)
                        && let Some(at) = def.field("at").map(|col| rows.columns[col][i]).filter(|&at| at != 0)
                    {
                        annotation(mark, "first pixel (ns)", at);
                    }
                }
            })?;
        }
    }
    if let (Some(rows), Some(def)) = (recording.table("counters", from, to), recording.facts.get("counters")) {
        let (Some(site), Some(value)) = (def.field("site"), def.field("value")) else {
            return Ok(());
        };
        let mut tracks: HashMap<u64, u64> = HashMap::new();
        for i in 0..rows.len() {
            let next = GAUGES + tracks.len() as u64;
            let track = match tracks.get(&rows.columns[site][i]) {
                Some(&track) => track,
                None => {
                    tracks.insert(rows.columns[site][i], next);
                    trace.track(next, Some(TITLE), recording.site(rows.columns[site][i] as u32), |track| {
                        track.nested(8, |_| {});
                    })?;
                    next
                }
            };
            trace.event(rows.t[i], COUNTER, track, None, |counter| {
                counter.number(30, rows.columns[value][i]);
            })?;
        }
    }
    Ok(())
}

fn events(recording: &Recording, trace: &mut Trace<'_>, from: u64, to: u64) -> io::Result<()> {
    let mut streams: BTreeMap<u32, Stream> = BTreeMap::new();
    let mut last = from;
    let mut block = Vec::new();
    let mut entries: Vec<&crate::format::Entry> =
        recording.reader.blocks(schema::EVENTS.kind).filter(|entry| entry.t1 >= from && entry.t0 < to).collect();
    entries.sort_by_key(|entry| entry.offset);
    for entry in entries {
        block.clear();
        recording.decoded(entry, &mut block);
        let track = THREADS + u64::from(entry.stream);
        let stream = streams.entry(entry.stream).or_default();
        let first = !std::mem::replace(&mut stream.seen, true);
        for event in &block {
            let at = event.at;
            if matches!(event.what, What::Carried { .. }) && !first {
                continue;
            }
            if at >= from && !stream.entered {
                enter(trace, recording, stream, track, from, to)?;
            }
            if at < to {
                last = last.max(at);
            }
            match &event.what {
                What::Carried { site } | What::Begin { site, .. } => {
                    let arg = if let What::Begin { arg, .. } = &event.what { *arg } else { None };
                    if !stream.entered {
                        stream.before.push(Before::Span(*site, arg));
                    } else if at < to {
                        span(trace, recording, at, track, *site, arg)?;
                        stream.open += 1;
                    }
                }
                What::End if !stream.entered => {
                    if let Some(opened) = stream.before.iter().rposition(|before| matches!(before, Before::Span(..))) {
                        stream.before.remove(opened);
                    }
                }
                What::End => {
                    if at < to && stream.open > 0 {
                        stream.open -= 1;
                        trace.event(at, SLICE_END, track, None, |_| {})?;
                    }
                }
                What::Call { took, .. } | What::Wait { took, .. } => {
                    let end = at + took;
                    if end <= from || at >= to {
                        continue;
                    }
                    last = last.max(end.min(to));
                    let (name, held) = match &event.what {
                        What::Wait { place, holder, kind, object, .. } => (recording.wait(*kind, *place, 0, *object), recording.thread_of_tid(*holder)),
                        What::Call { slot, .. } => (recording.edge(*slot), None),
                        _ => continue,
                    };
                    if stream.entered {
                        whole(trace, at, end.min(to), track, &name, held.as_deref())?;
                    } else {
                        stream.before.push(Before::Whole(name, end, held));
                    }
                }
                What::Frame(_) => {}
            }
        }
    }
    let close = to.min(last);
    for (number, stream) in &mut streams {
        let track = THREADS + u64::from(*number);
        if !stream.entered {
            enter(trace, recording, stream, track, from, to)?;
        }
        for _ in 0..stream.open {
            trace.event(close, SLICE_END, track, None, |_| {})?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct Cpu {
    running: Option<u32>,
    last: u64,
    count: usize,
    times: Message,
    states: Message,
    tids: Message,
    priorities: Message,
    comms: Message,
    table: Vec<String>,
    interned: HashMap<Option<u32>, u64>,
}

struct Scheduling<'a> {
    recording: &'a Recording,
    cpus: BTreeMap<u64, Cpu>,
    on: HashMap<u32, u64>,
    from: u64,
    begun: bool,
}

impl Scheduling<'_> {
    fn flush(trace: &mut Trace<'_>, cpu: u64, core: &mut Cpu) -> io::Result<()> {
        if core.count == 0 {
            return Ok(());
        }
        trace.packet(|packet| {
            packet.nested(1, |bundle| {
                bundle.number(1, cpu).nested(4, |compact| {
                    for comm in &core.table {
                        compact.text(5, comm);
                    }
                    compact.bytes(1, &core.times.0).bytes(2, &core.states.0).bytes(3, &core.tids.0);
                    compact.bytes(4, &core.priorities.0).bytes(6, &core.comms.0);
                });
            });
        })?;
        for column in [&mut core.times, &mut core.states, &mut core.tids, &mut core.priorities, &mut core.comms] {
            column.0.clear();
        }
        core.table.clear();
        core.interned.clear();
        core.count = 0;
        Ok(())
    }

    fn switch(&mut self, trace: &mut Trace<'_>, cpu: u64, at: u64, state: u64, next: Option<u32>) -> io::Result<()> {
        let recording = self.recording;
        let core = self.cpus.entry(cpu).or_default();
        core.running = next;
        if !self.begun {
            return Ok(());
        }
        let at = at.max(core.last);
        core.times.varint(if core.count == 0 { at } else { at - core.last });
        core.last = at;
        core.states.varint(state);
        core.tids.varint(next.and_then(|stream| recording.threads.get(stream as usize)).map_or(0, |thread| thread.tid));
        core.priorities.varint(PRIORITY);
        let comm = match core.interned.get(&next) {
            Some(&comm) => comm,
            None => {
                let name = next.map_or_else(|| "swapper".to_owned(), |stream| recording.thread(stream));
                let short = name.char_indices().nth(15).map_or(name.len(), |(at, _)| at);
                core.table.push(name[..short].to_owned());
                core.interned.insert(next, core.table.len() as u64 - 1);
                core.table.len() as u64 - 1
            }
        };
        core.comms.varint(comm);
        core.count += 1;
        trace.done.switches += 1;
        if core.count >= BUNDLE {
            Self::flush(trace, cpu, core)?;
        }
        Ok(())
    }

    fn begin(&mut self, trace: &mut Trace<'_>) -> io::Result<()> {
        self.begun = true;
        let running: Vec<(u64, u32)> = self.cpus.iter().filter_map(|(&cpu, core)| Some((cpu, core.running?))).collect();
        for (cpu, stream) in running {
            self.switch(trace, cpu, self.from, SLEEPING, Some(stream))?;
        }
        Ok(())
    }

    fn row(&mut self, trace: &mut Trace<'_>, [at, stream, cpu, how]: [u64; 4]) -> io::Result<()> {
        if !self.begun && at >= self.from {
            self.begin(trace)?;
        }
        let stream = stream as u32;
        if how != u64::from(SWITCH_IN) {
            if self.on.get(&stream) != Some(&cpu) {
                return Ok(());
            }
            self.on.remove(&stream);
            let state = if how == u64::from(SWITCH_PREEMPTED) { RUNNABLE } else { SLEEPING };
            return self.switch(trace, cpu, at, state, None);
        }
        match self.on.insert(stream, cpu) {
            Some(still) if still == cpu => return Ok(()),
            Some(elsewhere) => self.switch(trace, elsewhere, at, SLEEPING, None)?,
            None => {}
        }
        if let Some(lost) = self.cpus.get(&cpu).and_then(|core| core.running) {
            self.on.remove(&lost);
        }
        self.switch(trace, cpu, at, SLEEPING, Some(stream))
    }

    fn end(&mut self, trace: &mut Trace<'_>, at: u64) -> io::Result<()> {
        if !self.begun {
            self.begin(trace)?;
        }
        let cpus: Vec<u64> = self.cpus.keys().copied().collect();
        for cpu in cpus {
            if self.cpus[&cpu].running.is_some() {
                self.switch(trace, cpu, at, RUNNABLE, None)?;
            }
            if let Some(core) = self.cpus.get_mut(&cpu) {
                Self::flush(trace, cpu, core)?;
            }
        }
        Ok(())
    }
}

fn scheduling(recording: &Recording, trace: &mut Trace<'_>, from: u64, to: u64) -> io::Result<()> {
    let back = from.saturating_sub(LOOK_BACK);
    let mut entries: Vec<&crate::format::Entry> =
        recording.reader.blocks(schema::SWITCHES.kind).filter(|entry| entry.t1 >= back && entry.t0 < to).collect();
    entries.sort_by_key(|entry| entry.t0);
    let mut state = Scheduling { recording, cpus: BTreeMap::new(), on: HashMap::new(), from, begun: false };
    let mut waiting: Vec<[u64; 4]> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Some(rows) = recording.reader.decode(entry) {
            let (times, streams, cpus, hows) = (rows.numbers("t"), rows.numbers("stream"), rows.numbers("cpu"), rows.bytes("how"));
            waiting.extend((0..rows.count).filter(|&i| times[i] >= back && times[i] < to).map(|i| [times[i], streams[i], cpus[i], u64::from(hows[i])]));
        }
        let until = entries.get(index + 1).map_or(u64::MAX, |next| next.t0);
        waiting.sort_unstable_by_key(|row| (row[0], row[3] == u64::from(SWITCH_IN)));
        let ready = waiting.partition_point(|row| row[0] < until);
        for row in waiting.drain(..ready) {
            state.row(trace, row)?;
        }
    }
    state.end(trace, to.min(recording.ended))
}

fn frequency(name: &str, unit: &str) -> Option<u64> {
    name.strip_prefix("cpu ")?.strip_suffix(" frequency").filter(|_| unit == "kHz")?.parse().ok()
}

fn system(recording: &Recording, trace: &mut Trace<'_>, from: u64, to: u64) -> io::Result<()> {
    let mut grouped = false;
    for (key, (name, unit, values)) in recording.system().iter().enumerate() {
        let held = values.iter().rev().find(|&&(at, _)| at < from).map(|&(_, value)| (from, value));
        let mut values = held.iter().chain(values.iter().filter(|&&(at, _)| at >= from && at < to)).peekable();
        if values.peek().is_none() {
            continue;
        }
        if let Some(cpu) = frequency(name, unit) {
            trace.packet(|packet| {
                packet.nested(1, |bundle| {
                    bundle.number(1, cpu);
                    for &(at, value) in values {
                        bundle.nested(2, |event| {
                            event.number(1, at).number(2, 0).nested(11, |frequency| {
                                frequency.number(1, value).number(2, cpu);
                            });
                        });
                    }
                });
            })?;
            continue;
        }
        if !std::mem::replace(&mut grouped, true) {
            trace.track(SYSTEM, None, "machine", |_| {})?;
        }
        let uuid = SYSTEM + 1 + key as u64;
        trace.track(uuid, Some(SYSTEM), name, |track| {
            track.nested(8, |counter| {
                counter.text(6, unit);
            });
        })?;
        for &(at, value) in values {
            trace.event(at, COUNTER, uuid, None, |event| {
                event.number(30, value);
            })?;
        }
    }
    Ok(())
}

fn samples(recording: &Recording, symbols: &Symbols, trace: &mut Trace<'_>, pid: u64, from: u64, to: u64) -> io::Result<()> {
    let mut stacks: HashSet<u64> = HashSet::new();
    let mut frames: HashSet<u32> = HashSet::new();
    let mut functions: HashSet<u32> = HashSet::new();
    let mut modules: HashSet<u32> = HashSet::new();
    let cut = symbols.frame_function.len() as u32 + 1;
    for entry in recording.reader.blocks(schema::SAMPLES.kind).filter(|entry| entry.t1 >= from && entry.t0 < to) {
        let Some(rows) = recording.reader.decode(entry) else {
            continue;
        };
        let (times, streams, ids, cpus) = (rows.numbers("t"), rows.numbers("stream"), rows.numbers("stack"), rows.numbers("cpu"));
        for i in (0..rows.count).filter(|&i| times[i] >= from && times[i] < to) {
            let tid = recording.threads.get(streams[i] as usize).map_or(0, |thread| thread.tid);
            let mut interned = Message::default();
            if stacks.insert(ids[i]) {
                let mut walked = Vec::new();
                let mut node = ids[i];
                while node >= schema::FIRST_STACK && walked.len() < 512 {
                    walked.push(symbols.stack_frame.get(node as usize).copied().unwrap_or(u32::MAX));
                    node = u64::from(symbols.stack_parent.get(node as usize).copied().unwrap_or(0));
                }
                if node == schema::STACK_CUT {
                    walked.push(cut);
                }
                for &frame in &walked {
                    if !frames.insert(frame) {
                        continue;
                    }
                    let function = if frame == cut { u32::MAX - 1 } else { symbols.frame_function.get(frame as usize).copied().unwrap_or(u32::MAX) };
                    let module = symbols.frame_module.get(frame as usize).copied().unwrap_or(0);
                    if functions.insert(function) {
                        let name = if frame == cut { "[the stack was cut here]" } else { symbols.name(function) };
                        interned.nested(5, |entry| {
                            entry.number(1, u64::from(function) + 1).bytes(2, name.as_bytes());
                        });
                    }
                    if modules.insert(module) {
                        let path = symbols.modules.get(&module).map_or("?", String::as_str);
                        interned.nested(17, |entry| {
                            entry.number(1, u64::from(module) + 1).bytes(2, path.rsplit('/').next().unwrap_or(path).as_bytes());
                        });
                        interned.nested(19, |mapping| {
                            mapping.number(1, u64::from(module) + 1).number(7, u64::from(module) + 1);
                        });
                    }
                    interned.nested(6, |entry| {
                        entry.number(1, u64::from(frame) + 1).number(2, u64::from(function) + 1).number(3, u64::from(module) + 1);
                    });
                }
                interned.nested(7, |stack| {
                    stack.number(1, ids[i] + 1);
                    for &frame in walked.iter().rev() {
                        stack.number(2, u64::from(frame) + 1);
                    }
                });
            }
            trace.sequenced(times[i], |packet| {
                if !interned.0.is_empty() {
                    packet.bytes(12, &interned.0);
                }
                packet.nested(66, |sample| {
                    sample.number(1, cpus[i]).number(2, pid).number(3, tid).number(4, ids[i] + 1).number(5, 2);
                });
            })?;
            trace.done.samples += 1;
        }
    }
    Ok(())
}
