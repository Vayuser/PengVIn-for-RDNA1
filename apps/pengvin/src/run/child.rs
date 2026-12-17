use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use serde::Serialize;

use super::channel::{self, Message};
use super::failure::{At, Failure};
use super::report::{Event, Reporter};
use super::spec::{Prepared, Spec};

static CHILD: AtomicI32 = AtomicI32::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);
static SIGNALLED: AtomicBool = AtomicBool::new(false);
static STOPS: AtomicI32 = AtomicI32::new(0);
const WATCHED: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

pub fn stop() {
    STOPPED.store(true, Ordering::SeqCst);
    let again = STOPS.fetch_add(1, Ordering::SeqCst) > 0;
    let child = CHILD.load(Ordering::SeqCst);
    if child > 0 {
        unsafe { libc::kill(-child, if again { libc::SIGKILL } else { libc::SIGTERM }) };
    }
}

extern "C" fn on_signal(_: libc::c_int) {
    SIGNALLED.store(true, Ordering::SeqCst);
    stop();
}

fn handle(handler: libc::sighandler_t) {
    for signal in WATCHED {
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handler;
            action.sa_flags = libc::SA_RESTART;
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

pub struct Watch(());

pub fn watch() -> Watch {
    STOPPED.store(false, Ordering::SeqCst);
    SIGNALLED.store(false, Ordering::SeqCst);
    STOPS.store(0, Ordering::SeqCst);
    handle(on_signal as extern "C" fn(libc::c_int) as usize);
    Watch(())
}

impl Drop for Watch {
    fn drop(&mut self) {
        handle(libc::SIG_DFL);
    }
}

pub fn stopped() -> bool {
    STOPPED.load(Ordering::SeqCst)
}

pub fn signalled() -> bool {
    SIGNALLED.load(Ordering::SeqCst)
}

pub struct Tracked(());

pub fn track(group: i32) -> Tracked {
    CHILD.store(group, Ordering::SeqCst);
    Tracked(())
}

impl Drop for Tracked {
    fn drop(&mut self) {
        CHILD.store(0, Ordering::SeqCst);
    }
}

struct Held(libc::sigset_t);

impl Held {
    fn signals() -> Self {
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            let mut old: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in WATCHED {
                libc::sigaddset(&mut set, signal);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut old);
            Self(old)
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

impl Exit {
    pub fn code(self) -> i32 {
        match self {
            Self::Code(code) => code,
            Self::Signal(signal) => 128 + signal,
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        ExitCode::from(u8::try_from(exit.code()).unwrap_or(u8::MAX))
    }
}

pub struct Ran {
    pub exit: Exit,
    pub said: Vec<Message>,
}

pub fn run<H: Serialize>(
    spec: &Spec<H>,
    reporter: &Reporter,
    log: Option<&File>,
) -> Result<Option<Ran>, Failure> {
    watched(spec, reporter, log, &|_| {})
}

pub fn watched<H: Serialize>(
    spec: &Spec<H>,
    reporter: &Reporter,
    log: Option<&File>,
    spawned: &dyn Fn(i32),
) -> Result<Option<Ran>, Failure> {
    let Prepared {
        mut command,
        handoff,
        channel,
    } = spec.prepare()?;
    let (mut output, sink) = std::io::pipe().at("a pipe")?;
    command.stdout(sink.try_clone().at("a pipe")?).stderr(sink);
    let held = Held::signals();
    if stopped() {
        return Ok(None);
    }
    let original_mask = held.0;
    // The parent blocks stop signals until CHILD is set. The child needs its original mask at exec.
    // SAFETY: sigprocmask is async-signal-safe and the mask is owned by this closure.
    unsafe {
        command.pre_exec(move || {
            if libc::sigprocmask(libc::SIG_SETMASK, &original_mask, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().at(format_args!(
        "starting {}",
        command.get_program().to_string_lossy()
    ))?;
    let pid = child.id() as i32;
    let tracked = track(pid);
    spawned(pid);
    drop(held);
    drop(command);
    drop(handoff);
    let listened = channel.map(|(reader, writer)| {
        drop(writer);
        reader
    });
    let mut said = Vec::new();
    let status = std::thread::scope(|scope| {
        let mut log = log.and_then(|file| file.try_clone().ok());
        scope.spawn(move || {
            let mut chunk = [0u8; 16384];
            loop {
                match output.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        if let Some(log) = &mut log {
                            let _ = log.write_all(&chunk[..read]);
                        }
                        reporter.output(&chunk[..read]);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        });
        let heard = listened.map(|reader| {
            scope.spawn(move || {
                let mut heard = Vec::new();
                channel::listen(reader, |message| match message {
                    Message::Progress(progress) => reporter.event(Event::Shaders(progress)),
                    other => heard.push(other),
                });
                heard
            })
        });
        let status = child.wait();
        drop(tracked);
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        if let Some(heard) = heard {
            said = heard.join().unwrap_or_default();
        }
        status
    });
    let status = status.at("waiting for the child")?;
    let exit = match (status.code(), status.signal()) {
        (Some(code), _) => Exit::Code(code),
        (None, signal) => Exit::Signal(signal.unwrap_or(libc::SIGKILL)),
    };
    Ok(Some(Ran { exit, said }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_child_keeps_the_signal_mask_from_before_spawn() {
        let blocked = |hex: &str| u64::from_str_radix(hex.trim(), 16).unwrap();
        let stop_signals = WATCHED
            .iter()
            .fold(0, |mask, signal| mask | (1 << (signal - 1)));
        let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
        let original = status
            .lines()
            .find_map(|line| line.strip_prefix("SigBlk:"))
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("read-mask");
        std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS=: read -r name value; do
    if test "$name" = SigBlk; then
        printf '%s\n' "$value"
        break
    fi
done < /proc/self/status
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = temp.path().join("mask");
        let file = File::create(&path).unwrap();
        let spec = Spec {
            unit: None,
            exe: script,
            command: "read-mask",
            env: Default::default(),
            handoff: (),
            channel: false,
            inherit: Vec::new(),
            tail: Vec::new(),
        };

        let result = run(&spec, &Reporter::new(true), Some(&file))
            .unwrap()
            .unwrap();

        assert_eq!(result.exit, Exit::Code(0));
        let child = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            blocked(&child) & stop_signals,
            blocked(original) & stop_signals,
            "child SigBlk: {child}"
        );
    }
}
