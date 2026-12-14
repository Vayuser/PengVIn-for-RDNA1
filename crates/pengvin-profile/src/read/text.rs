use std::fmt::Write;

pub fn ms(nanos: u64) -> String {
    let value = nanos as f64 / 1e6;
    match value {
        v if v >= 100.0 => format!("{v:.0}"),
        v if v >= 10.0 => format!("{v:.1}"),
        v if v >= 0.1 => format!("{v:.2}"),
        v if v >= 0.001 => format!("{v:.3}"),
        v if v > 0.0 => "<0.001".to_owned(),
        _ => "0".to_owned(),
    }
}

pub fn clock(nanos: u64) -> String {
    let millis = nanos / 1_000_000;
    format!("{}:{:02}.{:03}", millis / 60_000, millis / 1000 % 60, millis % 1000)
}

pub fn length(nanos: u64) -> String {
    let seconds = nanos / 1_000_000_000;
    match seconds {
        0..60 => format!("{:.1}s", nanos as f64 / 1e9),
        60..3600 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

pub fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.0} KB", bytes as f64 / 1024.0),
        1_048_576..1_073_741_824 => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
        _ => format!("{:.2} GB", bytes as f64 / 1_073_741_824.0),
    }
}

pub fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub fn percent(part: u64, whole: u64) -> String {
    let share = part as f64 * 100.0 / whole.max(1) as f64;
    match share {
        s if s >= 10.0 => format!("{s:.0}%"),
        s if s >= 0.05 => format!("{s:.1}%"),
        s if s > 0.0 => "<0.1%".to_owned(),
        _ => "0%".to_owned(),
    }
}

pub fn percentile(sorted: &[u64], percent: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[(sorted.len() * percent / 100).min(sorted.len() - 1)]
}

fn closes(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    for at in open..bytes.len() {
        match bytes[at] {
            b'<' => depth += 1,
            b'>' if at > 0 && bytes[at - 1] == b'-' => {}
            b'>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

fn top_level(text: &str, needle: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    for at in 0..bytes.len() {
        match bytes[at] {
            b'<' | b'(' | b'[' => depth += 1,
            b'>' if at > 0 && bytes[at - 1] == b'-' => {}
            b'>' | b')' | b']' => depth = depth.saturating_sub(1),
            _ if depth == 0 && text[at..].starts_with(needle) => return Some(at),
            _ => {}
        }
    }
    None
}

fn last_segments(path: &str) -> &str {
    let mut cut = path.len();
    let mut kept = 0;
    while let Some(at) = path[..cut].rfind("::") {
        let segment = &path[at + 2..cut];
        kept += 1;
        cut = at;
        if !segment.starts_with('{') || kept >= 3 {
            return &path[at + 2..];
        }
    }
    path
}

fn inner(arguments: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        out.push_str(last_segments(word));
        word.clear();
    };
    for c in arguments.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '{' | '}' | '#') {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

fn squeeze(text: &str, out: &mut String) {
    let mut at = 0;
    while let Some(open) = text[at..].find('<').map(|found| at + found) {
        let Some(close) = closes(text, open) else {
            break;
        };
        out.push_str(&text[at..open]);
        let arguments = inner(&text[open + 1..close]);
        if arguments.chars().count() <= 56 {
            let _ = write!(out, "<{arguments}>");
        } else {
            out.push_str("<…>");
        }
        at = close + 1;
    }
    out.push_str(&text[at..]);
}

const WIDEST: usize = 96;

pub fn short(name: &str) -> String {
    let mut out = String::new();
    match name.strip_prefix('<').and_then(|_| closes(name, 0)) {
        Some(close) if name[close + 1..].starts_with("::") || close + 1 == name.len() => {
            let whole = &name[1..close];
            let subject = top_level(whole, " as ").map_or(whole, |at| &whole[..at]);
            squeeze(subject, &mut out);
            squeeze(&name[close + 1..], &mut out);
        }
        _ => squeeze(name, &mut out),
    }
    if out.chars().count() > WIDEST {
        let chars: Vec<char> = out.chars().collect();
        let tail = WIDEST / 2;
        let head: String = chars[..WIDEST - tail - 1].iter().collect();
        let end: String = chars[chars.len() - tail..].iter().collect();
        return format!("{head}…{end}");
    }
    out
}

pub fn api(name: &str) -> &str {
    match name.split_once('.') {
        Some((library, function)) if library.starts_with("api-ms-win-") || library.starts_with("ext-ms-") => function,
        _ => name,
    }
}

pub fn import(name: &str) -> String {
    match name.split_once(".?") {
        Some((module, mangled)) => format!("{module}.{}", mangled.split('@').next().unwrap_or(mangled)),
        None => name.to_owned(),
    }
}

pub fn joined(parts: &[String], most: usize) -> String {
    let mut out = parts.iter().take(most).cloned().collect::<Vec<_>>().join(" · ");
    if parts.len() > most {
        let _ = write!(out, " · {} more", parts.len() - most);
    }
    out
}
