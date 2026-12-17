//! The file in storage is never written by such a run: the title reads and writes a shadow under the cache folder.

/// `dev.title_set`: `name=value` pairs, separated by `;` or line ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleSet(Vec<(String, String)>);

pengvin_core::text!(TitleSet);

impl<'de> serde::Deserialize<'de> for TitleSet {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let spec = String::deserialize(deserializer)?;
        parse(&spec).map(Self).map_err(serde::de::Error::custom)
    }
}

impl serde::Serialize for TitleSet {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let pairs: Vec<String> = self.0.iter().map(|(name, value)| format!("{name}={value}")).collect();
        serializer.serialize_str(&pairs.join(";"))
    }
}

fn parse(spec: &str) -> Result<Vec<(String, String)>, String> {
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

fn apply(xml: &str, sets: &[(String, String)]) -> (Option<String>, Vec<Result<String, String>>) {
    let mut out = xml.to_owned();
    let notes: Vec<_> = sets
        .iter()
        .map(|(name, value)| {
            set_one(&mut out, name, value).map(|old| format!("{name}: {old} -> {value}"))
        })
        .collect();
    (notes.iter().any(Result::is_ok).then_some(out), notes)
}

fn settings_file(storage: &std::path::Path) -> std::path::PathBuf {
    storage.join("settings").join("settings.xml")
}

/// Writes the shadow of the title's settings file under `shadow_root` with the values changed and
/// points the title's paths of the file at it. Without the file (the title writes it on its first
/// run) nothing is changed.
pub fn setup(set: &TitleSet, storage: &std::path::Path, shadow_root: &std::path::Path) {
    if set.0.is_empty() {
        return;
    }
    let real = settings_file(storage);
    let xml = match std::fs::read_to_string(&real) {
        Ok(xml) => xml,
        Err(error) => {
            tracing::warn!(file = %real.display(), %error, "dev.title_set: the title's settings file is not there; nothing overridden");
            return;
        }
    };
    let (changed, notes) = apply(&xml, &set.0);
    for note in &notes {
        match note {
            Ok(line) => tracing::info!("title setting overridden: {line}"),
            Err(why) => tracing::warn!("title setting not overridden: {why}"),
        }
    }
    let Some(changed) = changed else { return };
    let shadow = settings_file(shadow_root);
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let dir = shadow_root.join("settings");
        std::fs::create_dir_all(&dir)?;
        if dir.canonicalize()? == storage.join("settings").canonicalize()? ||
            shadow.canonicalize().is_ok_and(|p| real.canonicalize().is_ok_and(|q| p == q)) {
            return Err(std::io::Error::other("settings and shadow share a location"));
        }
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(changed.as_bytes())?;
        file.persist(&shadow).map_err(|err| err.error)?;
        pengvin_win32::fs::redirect(&real, &shadow)
    })();
    if let Err(error) = written {
        tracing::error!(file = %shadow.display(), %error, "dev.title_set: could not install the settings shadow; nothing overridden");
        return;
    }
    tracing::info!(
        file = %real.display(),
        shadow = %shadow.display(),
        "the title reads and writes its settings file in the shadow this run; the file in storage is left as it is"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_applied_overrides_divert_settings_from_storage() {
        let xml = r#"<!--<x>skip</x>--><d><x value="1"/></d><x>2</x>"#;
        let pairs = parse("typo=7; d.x=3").unwrap();
        let (changed, notes) = apply(xml, &pairs);
        assert_eq!(changed.as_deref(), Some(r#"<!--<x>skip</x>--><d><x value="3"/></d><x>2</x>"#));
        assert!(matches!(notes.as_slice(), [Err(_), Ok(_)]));
        assert!(apply(xml, &pairs[..1]).0.is_none());
        for invalid in ["x", "d..x=1", "x=<tag>"] {
            assert!(parse(invalid).is_err());
        }
    }
}
