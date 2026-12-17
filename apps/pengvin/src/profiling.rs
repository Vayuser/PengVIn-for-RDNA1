use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow};
use pengvin_profile::read::{self, Recording};

#[derive(clap::Args)]
pub struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// A run's name or the start of it, or a .pvprof file. The latest when left out.
    #[arg(short, long, global = true, value_name = "RUN")]
    run: Option<String>,
    /// The answer as JSON, with what the text has.
    #[arg(long, global = true)]
    json: bool,
}

#[derive(clap::Args)]
struct Stretch {
    /// Only these frames, like 4211 or 4200..4300.
    #[arg(long, value_name = "N|A..B")]
    frames: Option<String>,
    /// Only this stretch of a scripted route: a stop's name, `to STOP` for the way to it, before, after, or route.
    #[arg(long, value_name = "STRETCH")]
    at: Option<String>,
    #[arg(short = 'n', long, default_value_t = 16)]
    limit: usize,
}

#[derive(clap::Args)]
struct Within {
    /// Only these frames, like 4211 or 4200..4300.
    #[arg(long, value_name = "N|A..B")]
    frames: Option<String>,
    /// Only this stretch of a scripted route: a stop's name, `to STOP` for the way to it, before, after, or route.
    #[arg(long, value_name = "STRETCH")]
    at: Option<String>,
    /// Only the threads with this in their name, or the one with this tid.
    #[arg(long, value_name = "NAME|TID")]
    thread: Option<String>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum By {
    /// Functions by the time in their own code, with the time under them next to it.
    Function,
    Module,
    /// Threads, with the processor's counters when recorded.
    Thread,
    /// Spans, timed calls, locks, waits and counts: how often, how long, and the frame each weighed most on.
    Span,
    /// System calls, ioctls by name, counted whole.
    Syscall,
    /// Our waits and the rest of the time off cpu, with who woke the thread.
    Wait,
    /// Functions by the instructions the processor tagged (profiling.ops): retire time, cache and tlb misses.
    Ops,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum CardBy {
    Shader,
    Pipeline,
    Pass,
    Kind,
    Queue,
    Frame,
    List,
    /// The title's call each command was issued under.
    Call,
    /// With --deep only: how long each stage's waves were in flight.
    Stage,
    /// Whose the command is: the title's own work, what we add, the upscaler's library.
    Owner,
    /// The place in our code that issued the command.
    Site,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum DiffBy {
    Checkpoint,
    Function,
    Module,
    Span,
    Syscall,
    Shader,
    Kind,
    Queue,
    Path,
    Cause,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum MemBy {
    Path,
    Cause,
    Resource,
    Frame,
    /// Bytes held on the card and its ram side: the kernel's count against ours, by owner.
    Owner,
}

#[derive(clap::Subcommand)]
enum Command {
    #[command(about = "CPU work, RDNA 4 counters, queue overlap and measurement coverage. Record with run --profiling=full.")]
    Limits {
        #[command(flatten)]
        stretch: Stretch,
    },
    #[command(about = "Frame timing, CPU and GPU work, memory, probe overhead and stage budgets.")]
    Picture {
        #[command(flatten)]
        stretch: Stretch,
    },
    /// The card's commands by whose they are, and for ours what issued each: the title's call and the place in our code.
    Card {
        #[command(flatten)]
        stretch: Stretch,
    },
    /// The title's calls into us and ours into the card's driver: how many a frame, the cpu under each, and what the runtime counts.
    Calls {
        #[command(flatten)]
        stretch: Stretch,
    },
    /// Locks threads waited on: how long a frame, who waited, who held, and where the holder took it.
    Locks {
        #[command(flatten)]
        stretch: Stretch,
    },
    /// Where the data the cpu touches lives, how each code runs (ipc, cache and tlb misses), and the functions that wait on memory.
    Memory {
        #[command(flatten)]
        stretch: Stretch,
    },
    /// A function instruction by instruction: where its samples landed, where the processor was held, and what
    /// the instructions followed there read and wrote (profiling.ops).
    Instructions {
        /// Its name whole, else every function with this in its name.
        function: String,
        #[command(flatten)]
        stretch: Stretch,
    },
    /// Recordings side by side: each stretch's frame time in every one, and what differs between them.
    Compare {
        /// The recordings, by name or the start of it.
        runs: Vec<String>,
    },
    /// Bytes that moved, a frame: from where to where, why, and how long from asked to done.
    Mem {
        /// Only these frames, like 4211 or 4200..4300.
        #[arg(long, value_name = "N|A..B")]
        frames: Option<String>,
        /// Only this stretch of a scripted route, by its name.
        #[arg(long, value_name = "STRETCH")]
        at: Option<String>,
        /// What a row is.
        #[arg(long, value_enum, default_value = "path")]
        by: MemBy,
        /// Only the moves where this holds, like to=vram, cause~kernel or bytes>1048576; given again, all hold.
        #[arg(long = "where", value_name = "FIELD=VALUE")]
        filters: Vec<String>,
        /// Instead of moves: where the bytes each deep frame bound live.
        #[arg(long)]
        deep: bool,
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: usize,
    },
    /// The card's time, command by command, grouped: what ran, how long a frame, its share and its worst frame.
    Gpu {
        /// Only these frames, like 4211 or 4200..4300: the frame whose lists the title handed over.
        #[arg(long, value_name = "N|A..B")]
        frames: Option<String>,
        /// Only this stretch of a scripted route, by its name.
        #[arg(long, value_name = "STRETCH")]
        at: Option<String>,
        /// What a row is.
        #[arg(long, value_enum, default_value = "shader")]
        by: CardBy,
        /// Only the commands where this holds, like kind=dispatch, shader~Gather, queue~compute or ms>0.5; given again, all hold.
        #[arg(long = "where", value_name = "FIELD=VALUE")]
        filters: Vec<String>,
        /// Only the deep frames, each command alone on the card, with what the card counted for it.
        #[arg(long)]
        deep: bool,
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: usize,
    },
    /// What a recording holds: each table, its rows and its size in the file.
    Tables,
    /// What holds the frame time: from each frame's end back through who woke whom, the card included.
    Holds {
        /// Only these frames, like 4211 or 4200..4300.
        #[arg(long, value_name = "N|A..B")]
        frames: Option<String>,
        /// Only this stretch of a scripted route, by its name.
        #[arg(long, value_name = "STRETCH")]
        at: Option<String>,
    },
    /// Puts in the kernel helper, the one part of profiling that runs with CAP_BPF and CAP_PERFMON: once, with sudo.
    Install,
    /// The facts a recording can hold, from the schema both the runtime and the driver are built from.
    Schema {
        /// As the C header the patched RADV includes.
        #[arg(long)]
        c: bool,
    },
    /// A recording's summary: frame times, where the cpu went, and the worst frames with what
    /// grew in each.
    Show {
        /// Only these frames, like 4200..4300.
        #[arg(long, value_name = "A..B")]
        frames: Option<String>,
        /// How many of the worst frames.
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: usize,
    },
    /// One frame: the time of its thread and of every thread busy in it, span by span, in ms.
    Frame {
        number: u64,
        /// Only the threads with this in their name, or the one with this tid, however idle.
        #[arg(long, value_name = "NAME|TID")]
        thread: Option<String>,
        /// How many levels of spans under a thread.
        #[arg(long, default_value_t = 8)]
        depth: usize,
    },
    /// Where the cpu time went, grouped: by function, module, thread, span, system call, wait or
    /// tagged instruction.
    Cpu {
        #[command(flatten)]
        within: Within,
        /// What a row is.
        #[arg(long, value_enum, default_value = "function")]
        by: By,
        /// Only the time under this function: in it and in what it called.
        #[arg(long, value_name = "FUNCTION")]
        under: Option<String>,
        /// Functions ordered by the time under each, not in their own code.
        #[arg(long)]
        total: bool,
        /// Only the rows where this holds, like syscall~CS, woken_by~dstorage or ms>1; with --by span, name~Present picks the spans shown in full.
        #[arg(long = "where", value_name = "FIELD=VALUE")]
        filters: Vec<String>,
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: usize,
    },
    /// Who called a function, as a tree of its callers by cpu time.
    Callers {
        /// Its name whole, else every function with this in its name.
        function: String,
        #[command(flatten)]
        within: Within,
        /// How many levels of callers.
        #[arg(long, default_value_t = 12)]
        depth: usize,
        /// The least share of the time, in percent, a line needs.
        #[arg(long, default_value_t = 3.0, value_name = "PERCENT")]
        min: f64,
    },
    /// What the threads ran, as a tree of calls by cpu time: from each thread's start, or from
    /// one function down.
    Tree {
        /// Its name whole, else every function with this in its name.
        function: Option<String>,
        #[command(flatten)]
        within: Within,
        /// How many levels of calls.
        #[arg(long, default_value_t = 12)]
        depth: usize,
        /// The least share of the time, in percent, a line needs.
        #[arg(long, default_value_t = 3.0, value_name = "PERCENT")]
        min: f64,
    },
    /// What moved between two recordings, a frame, aligned on the checkpoints of a scripted route
    /// both ran: frame times, the work done (instructions, card commands, bytes), cpu and spans.
    Diff {
        /// The recording to compare from.
        before: String,
        /// The recording to compare to: --run, or the latest, when left out.
        after: Option<String>,
        #[command(flatten)]
        within: Within,
        /// One table only, of these rows.
        #[arg(long, value_enum)]
        by: Option<DiffBy>,
        /// How many rows of each kind.
        #[arg(short = 'n', long, default_value_t = 12)]
        limit: usize,
    },
    /// The recording as a Perfetto trace, to look at in ui.perfetto.dev.
    Export {
        /// Only these frames, like 4211 or 4200..4300.
        #[arg(long, value_name = "N|A..B")]
        frames: Option<String>,
        /// Where the trace is written. Next to the recording when left out.
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
        /// Open it in the browser once written.
        #[arg(long)]
        open: bool,
    },
}

fn recordings() -> Result<PathBuf> {
    let resolved = crate::settings::resolve(None, None, &[]).map_err(|failure| anyhow!("{failure}"))?;
    Ok(resolved.settings.paths.logs.to_path_buf())
}

fn open(run: Option<&str>) -> Result<Recording> {
    let path = read::find(&recordings()?, run).map_err(|why| anyhow!(why))?;
    Recording::open(&path).map_err(|why| anyhow!("{}: {why}", path.display()))
}

fn range(text: &str) -> Result<(u64, u64)> {
    let (first, last) = text.split_once("..").unwrap_or((text, text));
    match (first.trim().parse(), last.trim().parse()) {
        (Ok(first), Ok(last)) if first <= last => Ok((first, last)),
        _ => Err(anyhow!("--frames {text}: expected a frame like 4211 or a range like 4200..4300")),
    }
}

const VIEWER: &str = "https://ui.perfetto.dev";
const VIEWER_READS: u16 = 9001;

fn show(path: &Path) -> Result<()> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", VIEWER_READS))
        .with_context(|| format!("127.0.0.1:{VIEWER_READS}, the one address {VIEWER} reads a trace from"))?;
    let name: String = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' })
        .collect();
    let url = format!("{VIEWER}/#!/?url=http://127.0.0.1:{VIEWER_READS}/{name}");
    let quiet = std::process::Stdio::null;
    let opened = std::process::Command::new("xdg-open").arg(&url).stdin(quiet()).stdout(quiet()).stderr(quiet()).status();
    if opened.is_ok_and(|status| status.success()) {
        eprintln!("opened {url}, which reads the trace from here: this ends once it has");
    } else {
        eprintln!("open {url}, which reads the trace from here: this ends once it has");
    }
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        for stream in listener.incoming() {
            if done.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            let Ok(stream) = stream else {
                continue;
            };
            let (name, done) = (&name, &done);
            scope.spawn(move || {
                if answer(stream, path, name).unwrap_or(false) {
                    done.store(true, std::sync::atomic::Ordering::Release);
                    let _ = std::net::TcpStream::connect(("127.0.0.1", VIEWER_READS));
                }
            });
        }
    });
    Ok(())
}

fn answer(mut stream: std::net::TcpStream, path: &Path, name: &str) -> std::io::Result<bool> {
    use std::io::{Read, Write};
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && head.len() < 16384 && stream.read(&mut byte)? == 1 {
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head);
    let mut request = head.lines().next().unwrap_or_default().split_ascii_whitespace();
    let allowed = format!("Access-Control-Allow-Origin: {VIEWER}\r\nCache-Control: no-cache\r\nConnection: close\r\n");
    match (request.next(), request.next()) {
        (Some("OPTIONS"), _) => {
            let granted = "Access-Control-Allow-Methods: GET\r\nAccess-Control-Allow-Headers: *\r\nAccess-Control-Allow-Private-Network: true\r\n";
            write!(stream, "HTTP/1.1 204 No Content\r\n{allowed}{granted}\r\n")?;
        }
        (Some("GET"), Some(asked)) if asked.strip_prefix('/') == Some(name) => {
            let mut file = std::fs::File::open(path)?;
            let length = file.metadata()?.len();
            write!(stream, "HTTP/1.1 200 OK\r\n{allowed}Content-Type: application/octet-stream\r\nContent-Length: {length}\r\n\r\n")?;
            return Ok(std::io::copy(&mut file, &mut stream)? == length);
        }
        _ => write!(stream, "HTTP/1.1 404 Not Found\r\n{allowed}Content-Length: 0\r\n\r\n")?,
    }
    Ok(false)
}

fn export(recording: &Recording, frames: Option<(u64, u64)>, output: Option<PathBuf>, json: bool, shown: bool) -> Result<(String, PathBuf)> {
    let span = frames.map(|(first, last)| recording.span(first, last)).transpose().map_err(|why| anyhow!(why))?;
    let path = output.unwrap_or_else(|| {
        let cut = match frames {
            Some((first, last)) if first == last => format!(".frame-{first}"),
            Some((first, last)) => format!(".frames-{first}-{last}"),
            None => String::new(),
        };
        let run = recording.path.file_stem().unwrap_or_default().to_string_lossy();
        recording.path.with_file_name(format!("{run}{cut}.perfetto-trace"))
    });
    let mut file = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&path).with_context(|| path.display().to_string())?);
    let done = read::perfetto(recording, span, &mut file).with_context(|| path.display().to_string())?;
    std::io::Write::flush(&mut file).with_context(|| path.display().to_string())?;
    if json {
        let value = serde_json::json!({
            "path": path,
            "bytes": done.bytes,
            "slices": done.slices,
            "samples": done.samples,
            "context_switches": done.switches,
        });
        return Ok((format!("{value}\n"), path));
    }
    let how = if shown { String::new() } else { format!("drop it on {VIEWER}, or let --open do it\n") };
    let text = format!(
        "{} ({:.1} MB: {} slices, {} samples, {} context switches)\n{how}",
        path.display(),
        done.bytes as f64 / 1e6,
        done.slices,
        done.samples,
        done.switches
    );
    Ok((text, path))
}

fn install() -> Result<String> {
    let exe = std::env::current_exe()?;
    let built = exe.with_file_name("pengvin-kernel");
    if !built.is_file() {
        return Err(anyhow!("{} is not built: cargo build -p pengvin-kernel with this build's profile", built.display()));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| anyhow!("no HOME"))?;
    let target = home.join(".local/lib/pengvin/pengvin-kernel");
    std::fs::create_dir_all(target.parent().unwrap_or(&home))?;
    let fresh = target.with_extension("new");
    std::fs::copy(&built, &fresh).with_context(|| fresh.display().to_string())?;
    std::fs::rename(&fresh, &target).with_context(|| target.display().to_string())?;
    let granted = std::process::Command::new("sudo").args(["setcap", "cap_bpf,cap_perfmon+ep"]).arg(&target).status()?;
    if !granted.success() {
        return Err(anyhow!("sudo setcap cap_bpf,cap_perfmon+ep {} did not succeed", target.display()));
    }
    Ok(format!("{}: CAP_BPF and CAP_PERFMON; recordings now hold what the kernel saw\n", target.display()))
}

fn within(recording: &Recording, within: &Within) -> Result<Option<(u64, u64)>> {
    let frames = within.frames.as_deref().map(range).transpose()?;
    read::picture::frames_of(recording, frames, within.at.as_deref()).map_err(|why| anyhow!(why))
}

pub fn run(cli: Cli) -> Result<ExitCode> {
    let json = cli.json;
    let run = cli.run.as_deref();
    let frames = |text: &Option<String>| text.as_deref().map(range).transpose();
    let failed = |why: String| anyhow!(why);
    let within = |recording: &Recording, only: &Option<String>, at: &Option<String>| -> Result<Option<(u64, u64)>> {
        read::picture::frames_of(recording, frames(only)?, at.as_deref()).map_err(failed)
    };
    let part = |which: read::picture::Part, stretch: &Stretch| -> Result<String> {
        let ask = read::picture::Ask { frames: frames(&stretch.frames)?, at: stretch.at.as_deref(), limit: stretch.limit, json };
        read::picture::part(&open(run)?, which, &ask).map_err(failed)
    };
    let text = match cli.command {
        None => read::list(&recordings()?, json).map_err(failed)?,
        Some(Command::Limits { stretch }) => {
            let ask = read::picture::Ask { frames: frames(&stretch.frames)?, at: stretch.at.as_deref(), limit: stretch.limit, json };
            read::limits::report(&open(run)?, &ask).map_err(failed)?
        }
        Some(Command::Picture { stretch }) => {
            let ask = read::picture::Ask { frames: frames(&stretch.frames)?, at: stretch.at.as_deref(), limit: stretch.limit, json };
            read::picture::picture(&open(run)?, &ask).map_err(failed)?
        }
        Some(Command::Card { stretch }) => part(read::picture::Part::Card, &stretch)?,
        Some(Command::Calls { stretch }) => part(read::picture::Part::Calls, &stretch)?,
        Some(Command::Locks { stretch }) => part(read::picture::Part::Locks, &stretch)?,
        Some(Command::Memory { stretch }) => part(read::picture::Part::Memory, &stretch)?,
        Some(Command::Instructions { function, stretch }) => {
            let recording = open(run)?;
            let chosen = read::picture::chosen(&recording, frames(&stretch.frames)?, stretch.at.as_deref()).map_err(failed)?;
            read::memory::instructions(&recording, recording.frames_in(chosen.from, chosen.to), &function, stretch.limit.min(4), json).map_err(failed)?
        }
        Some(Command::Compare { runs }) => {
            let opened = if runs.is_empty() { vec![open(run)?] } else { runs.iter().map(|run| open(Some(run))).collect::<Result<Vec<_>>>()? };
            read::compare::compare(&opened, json).map_err(failed)?
        }
        Some(Command::Gpu { frames: only, at, by, filters, deep, limit }) => {
            let filters = filters.iter().map(|text| read::query::parse(text)).collect::<Result<Vec<_>, _>>().map_err(failed)?;
            let by = match by {
                CardBy::Shader => read::gpu::By::Shader,
                CardBy::Pipeline => read::gpu::By::Pipeline,
                CardBy::Pass => read::gpu::By::Pass,
                CardBy::Kind => read::gpu::By::Kind,
                CardBy::Queue => read::gpu::By::Queue,
                CardBy::Frame => read::gpu::By::Frame,
                CardBy::List => read::gpu::By::List,
                CardBy::Call => read::gpu::By::Call,
                CardBy::Stage => read::gpu::By::Stage,
                CardBy::Owner => read::gpu::By::Owner,
                CardBy::Site => read::gpu::By::Site,
            };
            let recording = open(run)?;
            let ask = read::gpu::Gpu { frames: within(&recording, &only, &at)?, deep, by, filters: &filters, limit, json };
            read::gpu::gpu(&recording, &ask).map_err(failed)?
        }
        Some(Command::Install) => install()?,
        Some(Command::Tables) => open(run)?.held(),
        Some(Command::Holds { frames: only, at }) => read::holds::show(&open(run)?, frames(&only)?, at.as_deref(), json).map_err(failed)?,
        Some(Command::Mem { frames: only, at, by, filters, deep, limit }) => {
            let filters = filters.iter().map(|text| read::query::parse(text)).collect::<Result<Vec<_>, _>>().map_err(failed)?;
            let by = match by {
                MemBy::Path => read::mem::By::Path,
                MemBy::Cause => read::mem::By::Cause,
                MemBy::Resource => read::mem::By::Resource,
                MemBy::Frame => read::mem::By::Frame,
                MemBy::Owner => read::mem::By::Owner,
            };
            let recording = open(run)?;
            let ask = read::mem::Mem { frames: within(&recording, &only, &at)?, deep, by, filters: &filters, limit, json };
            read::mem::mem(&recording, &ask).map_err(failed)?
        }
        Some(Command::Schema { c }) => {
            if c {
                pengvin_probe::facts::c_header()
            } else {
                pengvin_probe::facts::describe()
            }
        }
        Some(Command::Show { frames: only, limit }) => read::show(&open(run)?, frames(&only)?, limit, json).map_err(failed)?,
        Some(Command::Frame { number, thread, depth }) => read::frame(&open(run)?, number, thread.as_deref(), depth.max(1), json).map_err(failed)?,
        Some(Command::Cpu { within, by, under, total, filters, limit }) => {
            let recording = open(run)?;
            let cpu = read::Cpu { frames: self::within(&recording, &within)?, thread: within.thread.as_deref(), under: under.as_deref(), limit, json };
            let filters = filters.iter().map(|text| read::query::parse(text)).collect::<Result<Vec<_>, _>>().map_err(failed)?;
            let ask = read::blocked::Ask { frames: cpu.frames, thread: cpu.thread, filters: &filters, limit, json };
            let plain = |what: &str| {
                if filters.is_empty() { Ok(()) } else { Err(anyhow!("--where is for --by span, syscall and wait; {what} rows take --thread, --frames and --under")) }
            };
            match by {
                By::Function => plain("function").and_then(|()| read::top(&recording, &cpu, read::By::Function, total).map_err(failed))?,
                By::Module => plain("module").and_then(|()| read::top(&recording, &cpu, read::By::Module, total).map_err(failed))?,
                By::Thread => plain("thread").and_then(|()| read::top(&recording, &cpu, read::By::Thread, total).map_err(failed))?,
                By::Ops => plain("ops").and_then(|()| read::ops::ops(&recording, &cpu).map_err(failed))?,
                By::Syscall => read::blocked::syscalls(&recording, &ask).map_err(failed)?,
                By::Wait => read::blocked::waits(&recording, &ask).map_err(failed)?,
                By::Span => {
                    let name = match filters.as_slice() {
                        [] => None,
                        [only] if only.field == "name" && matches!(only.op, read::query::Op::Is | read::query::Op::Has) => Some(only.value.clone()),
                        _ => return Err(anyhow!("--by span takes one --where, name~TEXT: the spans with it in their name, in full")),
                    };
                    read::spans(&recording, cpu.frames, cpu.thread, name.as_deref(), limit, json).map_err(failed)?
                }
            }
        }
        Some(Command::Callers { function, within, depth, min }) => {
            let recording = open(run)?;
            let cpu = read::Cpu { frames: self::within(&recording, &within)?, thread: within.thread.as_deref(), under: None, limit: 0, json };
            read::callers(&recording, &function, &cpu, depth.max(1), min).map_err(failed)?
        }
        Some(Command::Tree { function, within, depth, min }) => {
            let recording = open(run)?;
            let cpu = read::Cpu { frames: self::within(&recording, &within)?, thread: within.thread.as_deref(), under: None, limit: 0, json };
            read::tree(&recording, function.as_deref(), &cpu, depth.max(1), min).map_err(failed)?
        }
        Some(Command::Diff { before, after, within, by, limit }) => {
            let (before, after) = (open(Some(&before))?, open(after.as_deref().or(run))?);
            let by = by.map(|by| match by {
                DiffBy::Checkpoint => read::diff::By::Checkpoint,
                DiffBy::Function => read::diff::By::Function,
                DiffBy::Module => read::diff::By::Module,
                DiffBy::Span => read::diff::By::Span,
                DiffBy::Syscall => read::diff::By::Syscall,
                DiffBy::Shader => read::diff::By::Shader,
                DiffBy::Kind => read::diff::By::Kind,
                DiffBy::Queue => read::diff::By::Queue,
                DiffBy::Path => read::diff::By::Path,
                DiffBy::Cause => read::diff::By::Cause,
            });
            let ask = read::diff::Ask { frames: self::within(&after, &within)?, thread: within.thread.as_deref(), by, limit, json };
            read::diff::diff(&before, &after, &ask).map_err(failed)?
        }
        Some(Command::Export { frames: only, output, open: shown }) => {
            let recording = open(run)?;
            let (text, path) = export(&recording, frames(&only)?, output, json, shown)?;
            print!("{text}");
            return if shown { show(&path) } else { Ok(()) }.map(|()| ExitCode::SUCCESS);
        }
    };
    let _ = std::io::Write::write_all(&mut std::io::stdout().lock(), text.as_bytes());
    Ok(ExitCode::SUCCESS)
}

pub fn attach(fd: i32) -> Result<()> {
    let options = pengvin_probe::Options { expand: crate::settings::get().profiling.expand.clone() };
    pengvin_probe::attach(fd, options).map_err(|why| anyhow!("the probes: {why}"))?;
    let exe = std::fs::read_link("/proc/self/exe")?;
    let symbols = pengvin_profile::symbols::Elf::load(&exe);
    let maps = std::fs::read_to_string("/proc/self/maps")?;
    let exe = exe.to_string_lossy();
    let bias = maps.lines().filter(|line| line.ends_with(&*exe)).find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let (start, _) = fields.next()?.split_once('-')?;
        fields.next()?.contains('x').then_some(())?;
        let offset = u64::from_str_radix(fields.next()?, 16).ok()?;
        symbols.as_ref()?.bias(u64::from_str_radix(start, 16).ok()?, offset)
    });
    pengvin_gpu::probe_boundaries(&|address| {
        let (_, name) = symbols.as_ref()?.find((address as u64).wrapping_sub(bias?))?;
        Some(pengvin_profile::symbols::boundary(&name))
    });
    Ok(())
}
