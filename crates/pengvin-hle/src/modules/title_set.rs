//! The file in storage is never written by such a run: the title reads and writes a shadow under the cache folder.

pub const VAR: &str = "PENGVIN_TITLE_SET";

pub fn parse(spec: &str) -> Result<Vec<(String, String)>, String> {
    spec.split([';', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|pair| {
            let (name, value) = pair
                .split_once('=')
                .ok_or_else(|| format!("{pair:?} is not name=value"))?;
            let (name, value) = (name.trim(), value.trim());
            let part_ok =
                |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !name.split('.').all(part_ok) {
                return Err(format!("{name:?} is not an element name"));
            }
            if value.contains(['"', '<', '>', '&']) {
                return Err(format!(
                    "the value of {name} holds a character XML would need escaped"
                ));
            }
            Ok((name.to_owned(), value.to_owned()))
        })
        .collect()
}

fn find_outside_comment(xml: &str, from: usize, to: usize, needle: &str) -> Option<usize> {
    let hay = xml.as_bytes();
    let needle = needle.as_bytes();
    let mut at = from;
    while at < to {
        if hay[at..to].starts_with(b"<!--") {
            let end = xml[at + 4..to].find("-->")?;
            at = at + 4 + end + 3;
            continue;
        }
        if hay[at..to].starts_with(needle) {
            return Some(at);
        }
        at += 1;
    }
    None
}

fn find_start(xml: &str, from: usize, to: usize, name: &str) -> Option<usize> {
    let needle = format!("<{name}");
    let mut at = from;
    while let Some(i) = find_outside_comment(xml, at, to, &needle) {
        let after = xml.as_bytes().get(i + needle.len()).copied();
        if matches!(after, Some(b' ' | b'>' | b'/' | b'\t' | b'\r' | b'\n')) {
            return Some(i);
        }
        at = i + needle.len();
    }
    None
}

fn inner(xml: &str, start: usize, to: usize, name: &str) -> Option<(usize, usize)> {
    let tag_end = start + xml[start..to].find('>')? + 1;
    if xml[..tag_end].ends_with("/>") {
        return Some((tag_end, tag_end));
    }
    let close = find_outside_comment(xml, tag_end, to, &format!("</{name}>"))?;
    Some((tag_end, close))
}

fn set_one(xml: &mut String, name: &str, value: &str) -> Result<String, String> {
    let parts: Vec<&str> = name.split('.').collect();
    let (mut from, mut to) = (0, xml.len());
    for (i, part) in parts.iter().enumerate() {
        let start =
            find_start(xml, from, to, part).ok_or_else(|| format!("{name}: not in the file"))?;
        let (tag_end, close) =
            inner(xml, start, to, part).ok_or_else(|| format!("{name}: an element not closed"))?;
        if i + 1 < parts.len() {
            (from, to) = (tag_end, close);
            continue;
        }
        const ATTRIBUTE: &str = " value=\"";
        if let Some(a) = xml[start..tag_end].find(ATTRIBUTE) {
            let begin = start + a + ATTRIBUTE.len();
            let end = begin
                + xml[begin..tag_end]
                    .find('"')
                    .ok_or_else(|| format!("{name}: a value not closed"))?;
            let old = xml[begin..end].to_owned();
            xml.replace_range(begin..end, value);
            return Ok(old);
        }
        if close > tag_end && !xml[tag_end..close].contains('<') {
            let old = xml[tag_end..close].to_owned();
            xml.replace_range(tag_end..close, value);
            return Ok(old);
        }
        return Err(format!("{name}: holds other elements, not a value"));
    }
    unreachable!("a name has at least one part")
}

pub fn apply(xml: &str, sets: &[(String, String)]) -> (String, Vec<Result<String, String>>) {
    let mut out = xml.to_owned();
    let notes = sets
        .iter()
        .map(|(name, value)| {
            set_one(&mut out, name, value).map(|old| format!("{name}: {old} -> {value}"))
        })
        .collect();
    (out, notes)
}

pub fn settings_file(storage: &std::path::Path) -> std::path::PathBuf {
    storage.join("settings").join("settings.xml")
}
