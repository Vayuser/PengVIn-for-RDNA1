use super::Recording;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Before,
    Going,
    At,
    After,
    Whole,
}

#[derive(Clone, Debug)]
pub struct Stretch {
    pub name: String,
    pub stop: String,
    pub kind: Kind,
    pub from: u64,
    pub to: u64,
    pub first: u64,
    pub last: u64,
    pub count: usize,
}

impl Stretch {
    pub fn frames(&self) -> (u64, u64) {
        (self.first, self.last)
    }
}

pub fn stretches(recording: &Recording) -> Vec<Stretch> {
    let mut stops: Vec<(u64, u64, String, String, Kind)> = super::diff::segments(recording)
        .into_iter()
        .map(|((_, step), (name, began, ended))| {
            let (kind, stop) = match step {
                0 => (Kind::Going, name.trim_start_matches("on the way to ").to_owned()),
                _ => (Kind::At, name.trim_start_matches("at ").to_owned()),
            };
            (began, ended, name, stop, kind)
        })
        .collect();
    stops.sort();
    let whole = |name: &str, kind: Kind| (0, u64::MAX, name.to_owned(), String::new(), kind);
    match (stops.first().map(|stop| stop.0), stops.last().map(|stop| stop.1)) {
        (Some(first), Some(last)) => {
            stops.insert(0, (0, first, "before the route".to_owned(), String::new(), Kind::Before));
            stops.push((last, u64::MAX, "after the route".to_owned(), String::new(), Kind::After));
        }
        _ => stops.push(whole("the whole run", Kind::Whole)),
    }
    stops
        .into_iter()
        .filter_map(|(from, to, name, stop, kind)| {
            let inside = recording.frames_in(from, to);
            let (first, last) = (inside.first()?, inside.last()?);
            Some(Stretch { name, stop, kind, from: first.at, to: last.at + last.took, first: first.frame, last: last.frame, count: inside.len() })
        })
        .collect()
}

pub fn named(recording: &Recording, asked: &str) -> Result<Stretch, String> {
    let all = stretches(recording);
    let wanted = asked.trim().to_ascii_lowercase();
    let exact = |stretch: &&Stretch| stretch.name.eq_ignore_ascii_case(&wanted);
    let short = |stretch: &&Stretch| match stretch.kind {
        Kind::Before => wanted == "before",
        Kind::After => wanted == "after",
        Kind::Whole => wanted == "whole" || wanted == "run",
        Kind::At => stretch.stop.eq_ignore_ascii_case(&wanted),
        Kind::Going => wanted.strip_prefix("to ").or_else(|| wanted.strip_prefix("to:")).is_some_and(|stop| stretch.stop.eq_ignore_ascii_case(stop.trim())),
    };
    if let Some(found) = all.iter().find(exact).or_else(|| all.iter().find(short)) {
        return Ok(found.clone());
    }
    if wanted == "route" {
        let inside: Vec<&Stretch> = all.iter().filter(|stretch| matches!(stretch.kind, Kind::Going | Kind::At)).collect();
        if let (Some(first), Some(last)) = (inside.first(), inside.last()) {
            return Ok(Stretch {
                name: "the route".to_owned(),
                stop: String::new(),
                kind: Kind::Whole,
                from: first.from,
                to: last.to,
                first: first.first,
                last: last.last,
                count: inside.iter().map(|stretch| stretch.count).sum(),
            });
        }
    }
    let partial: Vec<&Stretch> = all.iter().filter(|stretch| stretch.name.to_ascii_lowercase().contains(&wanted)).collect();
    if let [only] = partial.as_slice() {
        return Ok((*only).clone());
    }
    let names: Vec<String> = all
        .iter()
        .map(|stretch| match stretch.kind {
            Kind::At => stretch.stop.clone(),
            Kind::Going => format!("to {}", stretch.stop),
            Kind::Before => "before".to_owned(),
            Kind::After => "after".to_owned(),
            Kind::Whole => "whole".to_owned(),
        })
        .collect();
    Err(format!("--at {asked}: no stretch by that name; this run has {}, and route for all its stops together", names.join(", ")))
}

pub fn of_frames(recording: &Recording, first: u64, last: u64) -> Result<Stretch, String> {
    let (from, to) = recording.span(first, last)?;
    Ok(Stretch { name: format!("frames {first}..{last}"), stop: String::new(), kind: Kind::Whole, from, to, first, last, count: recording.frames_in(from, to).len() })
}
