use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn fnv(state: &mut [u64; 2], bytes: &[u8]) {
    for &b in bytes {
        for (i, s) in state.iter_mut().enumerate() {
            *s ^= u64::from(b) ^ (i as u64 * 0x9e);
            *s = s.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

fn code(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    let blank = |out: &mut Vec<u8>| {
        if out.last().is_some_and(|b| *b != b' ') {
            out.push(b' ');
        }
    };
    while i < text.len() {
        let b = text[i];
        let next = text.get(i + 1).copied();
        match b {
            b'/' if next == Some(b'/') => {
                while i < text.len() && text[i] != b'\n' {
                    i += 1;
                }
                blank(&mut out);
            }
            b'/' if next == Some(b'*') => {
                let mut depth = 1;
                i += 2;
                while i < text.len() && depth > 0 {
                    if text[i] == b'/' && text.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if text[i] == b'*' && text.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                blank(&mut out);
            }
            b'"' => {
                out.push(b);
                i += 1;
                while i < text.len() {
                    out.push(text[i]);
                    match text[i] {
                        b'\\' => {
                            if let Some(&escaped) = text.get(i + 1) {
                                out.push(escaped);
                            }
                            i += 2;
                        }
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'r' if matches!(next, Some(b'"') | Some(b'#'))
                && !out
                    .last()
                    .is_some_and(|p| p.is_ascii_alphanumeric() || *p == b'_') =>
            {
                let mut j = i + 1;
                while text.get(j) == Some(&b'#') {
                    j += 1;
                }
                if text.get(j) != Some(&b'"') {
                    out.push(b);
                    i += 1;
                    continue;
                }
                let hashes = j - (i + 1);
                let mut end = j + 1;
                loop {
                    match text.get(end) {
                        None => break,
                        Some(b'"')
                            if text[end + 1..]
                                .iter()
                                .take(hashes)
                                .filter(|c| **c == b'#')
                                .count()
                                == hashes =>
                        {
                            end += 1 + hashes;
                            break;
                        }
                        Some(_) => end += 1,
                    }
                }
                let end = end.min(text.len());
                out.extend_from_slice(&text[i..end]);
                i = end;
            }
            b'\'' => {
                let len = match (next, text.get(i + 2)) {
                    (Some(b'\\'), _) => text[i + 2..]
                        .iter()
                        .position(|c| *c == b'\'')
                        .map(|p| p + 3),
                    (Some(_), Some(b'\'')) => Some(3),
                    _ => None,
                };
                let len = len.unwrap_or(1).min(text.len() - i);
                out.extend_from_slice(&text[i..i + len]);
                i += len;
            }
            b if b.is_ascii_whitespace() => {
                blank(&mut out);
                i += 1;
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

fn main() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let mut list = Vec::new();
    files(&src, &mut list);
    list.retain(|p| {
        let rel = p.strip_prefix(&src).unwrap_or(p).to_string_lossy().replace('\\', "/");
        !rel.starts_with("harness/") && !rel.starts_with("gfx10/exec/")
    });
    list.sort();
    let mut state = [0xcbf2_9ce4_8422_2325u64, 0x8422_2325_cbf2_9ce4u64];
    let manifest = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .unwrap_or_default();
    fnv(&mut state, &manifest);
    for p in &list {
        let rel = p
            .strip_prefix(&src)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/");
        let text = code(&std::fs::read(p).unwrap_or_default());
        fnv(&mut state, rel.as_bytes());
        fnv(&mut state, &(text.len() as u64).to_le_bytes());
        fnv(&mut state, &text);
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("source_hash");
    std::fs::write(out, format!("{:016x}{:016x}", state[0], state[1])).unwrap();
}
