use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::channel::{self, Message};
use super::failure::{At, Failure};
use super::report::{Event, Reporter};
use super::spec::{Prepared, Spec};

static CHILD: AtomicI32 = AtomicI32::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);
static SIGNALLED: AtomicBool = AtomicBool::new(false);
static STOPS: AtomicI32 = AtomicI32::new(0);
static WATCHES: AtomicUsize = AtomicUsize::new(0);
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
    // Only the outermost watch resets the stop state and installs the handlers. A nested watch
    // (for example the one a session takes after the GUI already watches) must keep a pending
    // cancel, so a click between showing the Cancel affordance and starting the work still stops it.
    if WATCHES.fetch_add(1, Ordering::SeqCst) == 0 {
        STOPPED.store(false, Ordering::SeqCst);
        SIGNALLED.store(false, Ordering::SeqCst);
        STOPS.store(0, Ordering::SeqCst);
        handle(on_signal as extern "C" fn(libc::c_int) as usize);
    }
    Watch(())
}

impl Drop for Watch {
    fn drop(&mut self) {
        if WATCHES.fetch_sub(1, Ordering::SeqCst) == 1 {
            handle(libc::SIG_DFL);
        }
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
    // A cancel that arrived between the caller's `stopped()` check and this store saw CHILD == 0,
    // so recheck it here: an unsupervised child must not outlive a click the user already made.
    if stopped() {
        unsafe { libc::kill(-group, libc::SIGTERM) };
    }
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
    pub stop: Option<Stop>,
    pub transport_errors: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    Cancelled,
    StartupTimeout,
    WarmupTimeout,
    Timeout,
}

pub(crate) type Listener<'a> = dyn Fn(&Message, u64) + Sync + 'a;

pub(crate) struct Supervision<'a> {
    pub heard: &'a Listener<'a>,
    pub stop: &'a dyn Fn() -> Option<Stop>,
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
    watched_with_messages(spec, reporter, log, spawned, &|_, _| {})
}

pub(crate) fn watched_with_messages<H: Serialize>(
    spec: &Spec<H>,
    reporter: &Reporter,
    log: Option<&File>,
    spawned: &dyn Fn(i32),
    heard: &Listener<'_>,
) -> Result<Option<Ran>, Failure> {
    supervise(spec, reporter, log, spawned, heard, None)
}

pub(crate) fn supervised<H: Serialize>(
    spec: &Spec<H>,
    reporter: &Reporter,
    log: Option<&File>,
    supervision: Supervision<'_>,
) -> Result<Option<Ran>, Failure> {
    supervise(
        spec,
        reporter,
        log,
        &|_| {},
        supervision.heard,
        Some(supervision.stop),
    )
}

fn supervise<H: Serialize>(
    spec: &Spec<H>,
    reporter: &Reporter,
    log: Option<&File>,
    spawned: &dyn Fn(i32),
    heard_message: &Listener<'_>,
    stop: Option<&dyn Fn() -> Option<Stop>>,
) -> Result<Option<Ran>, Failure> {
    let Prepared {
        mut command,
        handoff,
        channel,
    } = spec.prepare()?;
    let (mut output, sink) = std::io::pipe().at("a pipe")?;
    command.stdout(sink.try_clone().at("a pipe")?).stderr(sink);
    let held = stop.is_none().then(Held::signals);
    if stopped() {
        return Ok(None);
    }
    if let Some(held) = &held {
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
    }
    let mut child = command.spawn().at(format_args!(
        "starting {}",
        command.get_program().to_string_lossy()
    ))?;
    let pid = child.id() as i32;
    // A supervised run has its own watch handling the stop, so the signal handler must not kill it twice.
    let tracked = stop.is_none().then(|| track(pid));
    spawned(pid);
    drop(held);
    drop(command);
    drop(handoff);
    let listened = channel.map(|(reader, writer)| {
        drop(writer);
        reader
    });
    let mut said = Vec::new();
    let mut transport_errors = 0;
    let waited = std::thread::scope(|scope| {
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
                let lost = channel::listen(reader, |message, lost| {
                    heard_message(&message, lost);
                    match message {
                        Message::Progress(progress) => reporter.event(Event::Shaders(progress)),
                        Message::BenchmarkRun { .. } | Message::Performance { .. } => {}
                        other => heard.push(other),
                    }
                });
                (heard, lost)
            })
        });
        let waited = if let Some(stop) = stop {
            let stop = watch_group(pid, stop);
            // Kill before reaping the leader so its group ID cannot have been reused.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            let status = child.wait();
            stop.and_then(|stop| status.map(|status| (status, stop)))
        } else {
            let status = child.wait();
            drop(tracked);
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            status.map(|status| (status, None))
        };
        if let Some(heard) = heard {
            (said, transport_errors) = heard.join().unwrap_or_else(|_| (Vec::new(), 1));
        }
        waited
    });
    let (status, stop) = waited.at("waiting for the child")?;
    let exit = match (status.code(), status.signal()) {
        (Some(code), _) => Exit::Code(code),
        (None, signal) => Exit::Signal(signal.unwrap_or(libc::SIGKILL)),
    };
    Ok(Some(Ran {
        exit,
        said,
        stop,
        transport_errors,
    }))
}

fn watch_group(pid: i32, stop: &dyn Fn() -> Option<Stop>) -> std::io::Result<Option<Stop>> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let pidfd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    let mut poll = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let mut stopping = None;
    loop {
        let ready = unsafe { libc::poll(&mut poll, 1, 50) };
        if ready > 0 {
            return Ok(stopping.map(|(reason, _)| reason));
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        if let Some((reason, deadline)) = stopping {
            if Instant::now() >= deadline {
                return Ok(Some(reason));
            }
        } else if let Some(reason) = stop() {
            unsafe { libc::kill(-pid, libc::SIGTERM) };
            let grace = pengvin_win32::psm::EXIT_DEADLINE + Duration::from_millis(250);
            stopping = Some((reason, Instant::now() + grace));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        crate::run::TEST_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn the_child_keeps_the_signal_mask_from_before_spawn() {
        let _serial = serial();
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

    #[test]
    fn a_nested_watch_keeps_a_cancel_that_arrived_before_it() {
        let _serial = serial();
        // Arrange: the GUI watches first, then the user clicks Cancel before the work starts.
        let outer = watch();
        stop();

        // Act: the session takes its own watch while the click is still pending.
        let nested = watch();

        // Assert: the nested watch neither resets the cancel nor restores the handlers on drop.
        assert!(stopped(), "nesting a watch erased the pending cancel");
        drop(nested);
        assert!(stopped(), "dropping the nested watch erased the pending cancel");
        drop(outer);
        STOPPED.store(false, Ordering::SeqCst);
        STOPS.store(0, Ordering::SeqCst);
    }

    /// Restores the process-global stop state even when the test panics.
    struct Reset;

    impl Drop for Reset {
        fn drop(&mut self) {
            STOPPED.store(false, Ordering::SeqCst);
            CHILD.store(0, Ordering::SeqCst);
            STOPS.store(0, Ordering::SeqCst);
        }
    }

    #[test]
    fn tracking_a_child_after_a_cancel_signals_the_group_it_stores() {
        let _serial = serial();
        let _reset = Reset;
        // Arrange: a real child in its own process group while a cancel is already recorded.
        let child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        STOPPED.store(true, Ordering::SeqCst);
        CHILD.store(0, Ordering::SeqCst);

        // Act: the caller checked stopped() before the cancel landed, then tracks the pid.
        let tracked = track(pid);

        // Assert: the late cancel reached the group, so a non-blocking wait reaps the child.
        let mut status = 0;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let waited = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            assert!(waited >= 0, "waitpid: {}", std::io::Error::last_os_error());
            if waited == pid {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the tracked child was never signalled"
            );
        }
        assert_eq!(
            std::process::ExitStatus::from_raw(status).signal(),
            Some(libc::SIGTERM),
            "the late cancel must reach the new child group"
        );
        drop(tracked);
    }
}
