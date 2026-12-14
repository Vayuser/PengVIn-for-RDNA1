use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::process::{Command, Stdio};
use pengvin_probe::Mutex;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

use pengvin_shader::spirv::rect_gs::{PixelReads, RectGsError, pixel_reads, rect_list_gs};

const OP_ENTRY_POINT: u32 = 15;
const OP_FUNCTION: u32 = 54;
const MODEL_VERTEX: u32 = 0;
const MODEL_FRAGMENT: u32 = 4;
const MODEL_COMPUTE: u32 = 5;

fn exec_model(words: &[u32]) -> Option<u32> {
    let mut at = 5;
    while at < words.len() {
        let (op, count) = (words[at] & 0xffff, (words[at] >> 16) as usize);
        if count == 0 || at + count > words.len() || op == OP_FUNCTION {
            return None;
        }
        if op == OP_ENTRY_POINT && count >= 2 {
            return Some(words[at + 1]);
        }
        at += count;
    }
    None
}

fn invalid(bytes: &[u8]) -> Option<String> {
    let mut child = match Command::new("spirv-val")
        .args(["--target-env", "vulkan1.3", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return Some(format!("spirv-val failed: {e}")),
    };
    // A module spirv-val rejects early closes its input before all of it is written.
    let _ = child.stdin.take().expect("piped").write_all(bytes);
    match child.wait_with_output() {
        Ok(out) if out.status.success() => None,
        Ok(out) => Some(
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .next()
                .unwrap_or("spirv-val failed")
                .to_owned(),
        ),
        Err(e) => Some(format!("spirv-val failed: {e}")),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn class(e: &RectGsError) -> String {
    match e {
        RectGsError::Malformed(m) => format!("Malformed: {m}"),
        RectGsError::NoPosition => "NoPosition".to_owned(),
        RectGsError::Unsupported(m) => format!("Unsupported: {m}"),
        RectGsError::TooManyOutputs { .. } => "TooManyOutputs".to_owned(),
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Vertex,
    Pixel,
    Other,
    Compute,
    Untranslated,
}

#[derive(Default)]
struct Counts {
    jobs: usize,
    no_vertex: usize,
    other_stage: usize,
    untranslated: usize,
    pairs: usize,
    made: usize,
    per_vertex: usize,
    per_primitive: usize,
    refused: BTreeMap<String, usize>,
}

struct Walk {
    send: SyncSender<(String, Vec<u32>)>,
    kinds: HashMap<[u8; 32], Kind>,
    reads: HashMap<[u8; 32], Result<PixelReads, RectGsError>>,
    done: HashSet<([u8; 32], Option<[u8; 32]>)>,
    place: Option<usize>,
    vertex: Option<([u8; 32], Vec<u32>)>,
    pixel: Option<[u8; 32]>,
    graphics: bool,
    other: bool,
    untranslated: bool,
    counts: Counts,
    list: Vec<String>,
}

impl Walk {
    fn new(send: SyncSender<(String, Vec<u32>)>) -> Self {
        Walk {
            send,
            kinds: HashMap::new(),
            reads: HashMap::new(),
            done: HashSet::new(),
            place: None,
            vertex: None,
            pixel: None,
            graphics: false,
            other: false,
            untranslated: false,
            counts: Counts::default(),
            list: Vec::new(),
        }
    }

    fn visit(&mut self, place: usize, key: [u8; 32], translate: &dyn Fn() -> (Duration, Vec<u32>)) {
        if self.place != Some(place) {
            self.flush();
            self.place = Some(place);
        }
        let known = self.kinds.get(&key).copied();
        let words = match known {
            None | Some(Kind::Vertex) => translate().1,
            Some(_) => Vec::new(),
        };
        let kind = known.unwrap_or_else(|| {
            let kind = if words.is_empty() {
                Kind::Untranslated
            } else {
                match exec_model(&words) {
                    Some(MODEL_VERTEX) => Kind::Vertex,
                    Some(MODEL_FRAGMENT) => Kind::Pixel,
                    Some(MODEL_COMPUTE) => Kind::Compute,
                    _ => Kind::Other,
                }
            };
            self.kinds.insert(key, kind);
            if matches!(kind, Kind::Pixel) {
                self.reads.insert(key, pixel_reads(&words));
            }
            kind
        });
        match kind {
            Kind::Compute => {}
            Kind::Untranslated => self.untranslated = true,
            Kind::Other => {
                self.graphics = true;
                self.other = true;
            }
            Kind::Vertex => {
                self.graphics = true;
                self.vertex = Some((key, words));
            }
            Kind::Pixel => {
                self.graphics = true;
                self.pixel = Some(key);
            }
        }
    }

    fn refuse(&mut self, label: &str, reason: String) {
        self.list.push(format!("{label} {reason}"));
        *self.counts.refused.entry(reason).or_default() += 1;
    }

    fn flush(&mut self) {
        if self.place.take().is_none() {
            return;
        }
        let vertex = self.vertex.take();
        let pixel = self.pixel.take();
        let graphics = std::mem::take(&mut self.graphics);
        let other = std::mem::take(&mut self.other);
        let untranslated = std::mem::take(&mut self.untranslated);
        if !graphics {
            return;
        }
        self.counts.jobs += 1;
        if untranslated {
            self.counts.untranslated += 1;
            return;
        }
        let Some((vertex_key, vertex_words)) = vertex else {
            self.counts.no_vertex += 1;
            return;
        };
        if other {
            self.counts.other_stage += 1;
            return;
        }
        if !self.done.insert((vertex_key, pixel)) {
            return;
        }
        self.counts.pairs += 1;
        let label = format!(
            "{}/{}",
            hex(&vertex_key),
            pixel.map_or_else(|| "-".to_owned(), |key| hex(&key))
        );
        let reads = match pixel {
            None => Ok(PixelReads::default()),
            Some(key) => self.reads[&key].clone(),
        };
        let reads = match reads {
            Ok(reads) => reads,
            Err(e) => {
                self.refuse(&label, format!("pixel stage: {}", class(&e)));
                return;
            }
        };
        if reads.per_vertex || reads.per_primitive {
            if reads.per_vertex {
                self.counts.per_vertex += 1;
                self.refuse(&label, "pixel stage reads per-vertex inputs".to_owned());
            }
            if reads.per_primitive {
                self.counts.per_primitive += 1;
                self.refuse(&label, "pixel stage reads per-primitive inputs".to_owned());
            }
            return;
        }
        match rect_list_gs(&vertex_words, &reads.copy) {
            Ok(stage) => {
                self.counts.made += 1;
                self.send.send((label, stage)).expect("a validating thread");
            }
            Err(e) => self.refuse(&label, class(&e)),
        }
    }

    fn finish(mut self) -> (Counts, Vec<String>) {
        self.flush();
        (self.counts, self.list)
    }
}

fn main() {
    let usage = || -> ! {
        eprintln!("usage: rect_stage_validity GAME_DIR [--target native|nvidia] [--list FILE]");
        std::process::exit(2);
    };
    let mut game = None;
    let mut named = None;
    let mut list = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--target" {
            let Some(name) = args.next() else { usage() };
            let Some(target) = name
                .to_str()
                .and_then(pengvin_gpu::d3d12x::precompile::named_target)
            else {
                usage()
            };
            named = Some(target);
        } else if arg == "--list" {
            let Some(file) = args.next() else { usage() };
            list = Some(file);
        } else if game.is_none() && !arg.to_string_lossy().starts_with("--") {
            game = Some(arg);
        } else {
            usage()
        }
    }
    let Some(game) = game else { usage() };
    if let Err(e) = Command::new("spirv-val")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        eprintln!("spirv-val (SPIRV-Tools) not found: {e}");
        std::process::exit(2);
    }
    if let Some(named) = named {
        pengvin_gpu::d3d12x::precompile::translate_for(named);
    }
    eprintln!(
        "{:?}",
        pengvin_gpu::d3d12x::precompile::translation_target()
    );

    let passed = Mutex::new(0usize);
    let failed: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
    let (send, receive) = sync_channel::<(String, Vec<u32>)>(64);
    let receive = Mutex::new(receive);
    let walked = std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            scope.spawn(|| {
                loop {
                    let Ok((label, words)) = receive.lock().unwrap().recv() else {
                        return;
                    };
                    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    match invalid(&bytes) {
                        None => *passed.lock().unwrap() += 1,
                        Some(reason) => failed.lock().unwrap().push((label, reason)),
                    }
                }
            });
        }
        let mut walk = Walk::new(send);
        let jobs = pengvin_gpu::d3d12x::precompile::translation_requests(
            game.as_ref(),
            false,
            |place, key, translate| walk.visit(place, key, translate),
        );
        // The stages are all sent when this returns, and the sender is dropped with `walk`.
        let (counts, lines) = walk.finish();
        jobs.map(|_| (counts, lines))
    });
    let (counts, mut lines) = match walked {
        Ok(walked) => walked,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let passed = passed.into_inner().unwrap();
    let mut failed = failed.into_inner().unwrap();
    failed.sort();
    lines.extend(
        failed
            .iter()
            .map(|(label, reason)| format!("{label} spirv-val: {reason}")),
    );
    if let Some(file) = list
        && let Err(e) = std::fs::write(
            &file,
            lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
        )
    {
        eprintln!("{}: {e}", file.to_string_lossy());
        std::process::exit(2);
    }

    println!("graphics jobs {}", counts.jobs);
    println!(
        "jobs with a stage the translator refused {}",
        counts.untranslated
    );
    println!("jobs with no vertex stage {}", counts.no_vertex);
    println!(
        "jobs with a stage besides vertex and pixel {}",
        counts.other_stage
    );
    println!("vertex and pixel pairs {}", counts.pairs);
    println!("stages made {}", counts.made);
    println!("spirv-val pass {passed}");
    println!("spirv-val fail {}", failed.len());
    println!("refused {}", counts.refused.values().sum::<usize>());
    println!("per-vertex readers {}", counts.per_vertex);
    println!("per-primitive readers {}", counts.per_primitive);
    for (reason, n) in &counts.refused {
        println!("refused {n} {reason}");
    }
    if counts.jobs == 0 {
        eprintln!("no graphics jobs (check GAME_DIR and paths.cache)");
    }
    if !failed.is_empty() {
        std::process::exit(1);
    }
}
