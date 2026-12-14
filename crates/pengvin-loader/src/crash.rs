
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use pengvin_probe::Mutex;

static LOG: OnceLock<PathBuf> = OnceLock::new();

static SAVE: Mutex<Vec<(usize, usize, PathBuf)>> = Mutex::new(Vec::new());

static SAID: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
const SAID_LINES: usize = 8;

pub fn report_crashes() -> Result<(), String> {
    pengvin_linux::crash::install(None)
}

pub fn log_crashes_to(file: PathBuf) -> Result<(), String> {
    pengvin_linux::crash::install(Some(&file))?;
    if LOG.set(file).is_ok() {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            prev(info);
            append_to_log(&format!(
                "PengVIn: panic on thread {:?}: {info}\n{}",
                std::thread::current().name().unwrap_or("?"),
                title_output()
            ));
            save_ranges();
        }));
    }
    Ok(())
}

pub fn note_title_output(line: &str) {
    if line.is_empty() {
        return;
    }
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.len() == SAID_LINES {
        said.pop_front();
    }
    said.push_back(line.to_owned());
}

fn title_output() -> String {
    let Ok(said) = SAID.try_lock() else {
        return String::new();
    };
    said.iter().map(|l| format!("  title said: {l}\n")).collect()
}

pub fn save_on_crash(ranges: Vec<(usize, usize, PathBuf)>) {
    *SAVE.lock().unwrap_or_else(|e| e.into_inner()) = ranges;
}

/// Writes each configured [`save_on_crash`] range using [`pengvin_linux::fault::read`] in 4 KiB
/// chunks so an unmapped or protected range never double-faults.
fn save_ranges() {
    let Ok(ranges) = SAVE.try_lock() else {
        return;
    };
    const CHUNK: usize = 4096;
    let mut buf = [0u8; CHUNK];
    for (base, len, path) in ranges.iter() {
        let mut out = Vec::with_capacity((*len).min(1024 * 1024));
        let mut offset = 0usize;
        let mut ok = true;
        while offset < *len {
            let n = (*len - offset).min(CHUNK);
            let Some(at) = base.checked_add(offset) else {
                ok = false;
                break;
            };
            if !pengvin_linux::fault::read(at, &mut buf[..n]) {
                ok = false;
                break;
            }
            out.extend_from_slice(&buf[..n]);
            offset += n;
        }
        if ok && !out.is_empty() {
            let _ = std::fs::write(path, &out);
        }
    }
}

pub fn log_crash(text: &str) {
    let trailing = if text.ends_with('\n') { "" } else { "\n" };
    let full = format!("{text}{trailing}{}", title_output());
    eprint!("{full}");
    append_to_log(&full);
    save_ranges();
}

pub(crate) fn log_supplement(text: &str) {
    let trailing = if text.ends_with('\n') { "" } else { "\n" };
    let full = format!("{text}{trailing}");
    eprint!("{full}");
    append_to_log(&full);
}

fn append_to_log(text: &str) {
    let Some(file) = LOG.get() else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = write!(
            f,
            "unix time {now}, process {}\n{text}\n",
            std::process::id()
        );
    }
}

pub fn locate(address: usize) -> String {
    crate::seh::report::place(address as u64)
}

pub fn memory_at(address: usize) -> String {
    let desc = pengvin_linux::crash::describe_address(address);
    if desc == "nothing mapped there" {
        return desc;
    }
    if let Some((name, base)) = crate::native_loader::module_at(address)
        && !desc.contains(", in ")
    {
        return format!("{desc}, in {name}+{:#x}", address - base);
    }
    desc
}
