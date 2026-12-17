#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use pengvin_probe::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub type Routine = unsafe extern "win64" fn(flag: u8, context: *mut c_void);

type Registration = (usize, Routine, usize);

static ROUTINES: Mutex<Vec<Registration>> = Mutex::new(Vec::new());
static CONSTRAINED: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

fn routines() -> MutexGuard<'static, Vec<Registration>> {
    ROUTINES.lock().unwrap_or_else(|e| e.into_inner())
}

fn constrained() -> MutexGuard<'static, Vec<Registration>> {
    CONSTRAINED.lock().unwrap_or_else(|e| e.into_inner())
}

const SUSPEND_DEADLINE: Duration = Duration::from_secs(1);
pub const EXIT_DEADLINE: Duration = Duration::from_secs(4);

static DEFERRALS: Mutex<Option<usize>> = Mutex::new(Some(0));
static DRAINED: Condvar = Condvar::new();

pub struct ExitDeferral(());

pub fn defer_exit() -> Option<ExitDeferral> {
    let mut pending = DEFERRALS.lock().unwrap_or_else(|e| e.into_inner());
    *pending.as_mut()? += 1;
    Some(ExitDeferral(()))
}

impl Drop for ExitDeferral {
    fn drop(&mut self) {
        let mut pending = DEFERRALS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = pending.as_mut() {
            *count -= 1;
            if *count == 0 {
                DRAINED.notify_all();
            }
        }
    }
}

const ERROR_INVALID_PARAMETER: u32 = 87;

fn register(
    mut list: MutexGuard<'static, Vec<Registration>>,
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    let Some(routine) = routine else {
        return ERROR_INVALID_PARAMETER;
    };
    if registration.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    list.push((id, routine, context as usize));
    // SAFETY: checked non-null; the title passes room for its registration.
    unsafe { registration.write(id) };
    0
}

/// # Safety
/// `registration` is null or writable.
pub unsafe extern "win64" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    register(routines(), routine, context, registration)
}

pub extern "win64" fn UnregisterAppStateChangeNotification(registration: usize) {
    routines().retain(|&(id, ..)| id != registration);
}

/// # Safety
/// `registration` is null or writable.
pub unsafe extern "win64" fn RegisterAppConstrainedChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    register(constrained(), routine, context, registration)
}

pub extern "win64" fn UnregisterAppConstrainedChangeNotification(registration: usize) {
    constrained().retain(|&(id, ..)| id != registration);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Then {
    Exit,
    /// Ended for signal `n` (`SIGTERM`, `SIGINT`): exit `128 + n` either way, the status a
    /// process ended by that signal has, so whoever sent it still reads it as theirs.
    Signal(libc::c_int),
    Exec(Vec<std::ffi::OsString>),
}

impl Then {
    fn status(&self, done: bool) -> i32 {
        match self {
            Then::Exit if done => 0,
            Then::Signal(n) => 128 + n,
            Then::Exit | Then::Exec(_) => 1,
        }
    }
}

/// How the process ends, set by the first [`end_title_then`]. Its lock is held while the process
/// ends, so whoever comes second (the routines or the deadline) waits and never ends it halfway.
static THEN: Mutex<Option<Then>> = Mutex::new(None);

static AFTER_SUSPEND: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

pub fn after_suspend(callback: fn()) {
    let _ = AFTER_SUSPEND.set(callback);
}

pub fn end_title(why: &'static str) {
    end_title_then(why, Then::Exit);
}

pub fn end_title_then(why: &'static str, then: Then) {
    static ENDING: AtomicBool = AtomicBool::new(false);
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    *THEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(then);
    let exit_by = Instant::now() + EXIT_DEADLINE;
    let constrain = constrained().clone();
    let suspend = routines().clone();
    tracing::info!(
        constrained = constrain.len(),
        routines = suspend.len(),
        "{why}: suspending the title"
    );
    // Not on the calling thread: titles hand the suspend to another thread
    // and wait for it inside the routine.
    let suspending = crate::thread::spawn_title_thread(
        "title suspend",
        0,
        move || {
            constrain_then_suspend(&constrain, &suspend);
            if let Some(callback) = AFTER_SUSPEND.get() {
                callback();
            }
            finish("title suspended", true, exit_by);
        },
    );
    if let Err(e) = suspending {
        tracing::error!("no thread to run the suspend routines on: {e}");
    }
    let deadline = pengvin_linux::thread::spawn(
        pengvin_linux::thread::Class::Background,
        "title suspend deadline",
        0,
        move || {
            std::thread::sleep(SUSPEND_DEADLINE);
            finish("title did not finish suspending in time", false, exit_by);
        },
    );
    if let Err(e) = deadline {
        tracing::error!("no thread to keep the suspend deadline on: {e}");
    }
}

fn finish(how: &str, done: bool, exit_by: Instant) {
    let mut then = THEN.lock().unwrap_or_else(|e| e.into_inner());
    let then = then.take().unwrap_or(Then::Exit);
    let pending = DEFERRALS.lock().unwrap_or_else(|e| e.into_inner());
    let (mut pending, _) = DRAINED
        .wait_timeout_while(pending, exit_by.saturating_duration_since(Instant::now()), |n| {
            *n != Some(0)
        })
        .unwrap_or_else(|e| e.into_inner());
    let remaining = pending.take().unwrap_or_default();
    drop(pending);
    if remaining != 0 {
        tracing::warn!(remaining, "the exit deadline expired with work still pending");
    }
    let mut status = then.status(done && remaining == 0);
    tracing::info!(status, "{how}; ending the title");
    if let Then::Exec(args) = &then {
        use std::os::unix::process::CommandExt;
        let error = std::env::current_exe()
            .map(|exe| {
                let mut command = std::process::Command::new(exe);
                command.args(args);
                // The relaunched title keeps the instance lock: no moment where another
                // `pengvin` could take it.
                pass_instance_lock();
                pengvin_linux::sys::write_profile();
                command.exec()
            })
            .unwrap_or_else(|e| e);
        tracing::error!(%error, ?args, "relaunch failed; the title just ends");
        status = 1;
    }
    pengvin_linux::sys::exit_now(status);
}

static SIGNAL_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static SIGNALLED: AtomicBool = AtomicBool::new(false);

const END_SIGNALS: [libc::c_int; 2] = [libc::SIGTERM, libc::SIGINT];

/// `SIGTERM` or `SIGINT`: the first one wakes the thread; a second one is fatal at once, so a
/// title that does not end can still be stopped. Only async-signal-safe calls.
extern "C" fn on_end_signal(sig: libc::c_int) {
    if SIGNALLED.swap(true, Ordering::SeqCst) {
        // SAFETY: async-signal-safe; the signal is blocked in this handler, so the raised one
        // arrives with the default action once it returns.
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
        return;
    }
    let byte = sig as u8;
    // SAFETY: a write of one byte to our own pipe.
    unsafe {
        libc::write(
            SIGNAL_PIPE.load(Ordering::Acquire),
            (&raw const byte).cast(),
            1,
        )
    };
}

pub fn end_on_signals() -> Result<(), String> {
    watch_end_signals(|sig| {
        let why = if sig == libc::SIGINT {
            "SIGINT"
        } else {
            "SIGTERM"
        };
        end_title_then(why, Then::Signal(sig));
    })
}

fn watch_end_signals(then: fn(libc::c_int)) -> Result<(), String> {
    use std::io::Read;
    use std::os::fd::IntoRawFd;
    let (mut read, write) = std::io::pipe().map_err(|e| format!("pipe2: {e}"))?;
    SIGNAL_PIPE.store(write.into_raw_fd(), Ordering::Release);
    std::thread::Builder::new()
        .name("end signals".into())
        .spawn(move || {
            let mut byte = [0u8];
            loop {
                match read.read(&mut byte) {
                    Ok(1) => {
                        then(libc::c_int::from(byte[0]));
                        return;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    _ => return,
                }
            }
        })
        .map_err(|e| format!("no thread for the end signals: {e}"))?;
    for sig in END_SIGNALS {
        // SAFETY: a handler that makes only async-signal-safe calls.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_end_signal as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
                return Err(format!(
                    "sigaction({sig}): {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
    }
    Ok(())
}

static HELD: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

pub fn hold_instance(path: &std::path::Path) -> Result<(), String> {
    let open: Vec<std::os::fd::RawFd> = std::fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    let file = match open.into_iter().find_map(|fd| adopt_instance_lock(fd, path)) {
        Some(file) => file,
        None => lock_instance(path).map_err(|refused| refused.to_string())?,
    };
    let _ = HELD.set(file);
    Ok(())
}

fn adopt_instance_lock(fd: std::os::fd::RawFd, path: &std::path::Path) -> Option<std::fs::File> {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::MetadataExt;
    let wanted = std::fs::metadata(path).ok()?;
    // SAFETY: an `fstat` into a local.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0
        || st.st_dev != wanted.dev()
        || st.st_ino != wanted.ino()
    {
        return None;
    }
    // SAFETY: `fd` is open (fstat answered) and names our lock file; nothing else owns it.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    Some(unsafe { std::fs::File::from_raw_fd(fd) })
}

fn pass_instance_lock() {
    use std::os::fd::AsRawFd;
    if let Some(file) = HELD.get() {
        // SAFETY: clears close-on-exec on our own descriptor, just before the exec.
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) };
    }
}

#[derive(Debug)]
enum Refused {
    Held(std::path::PathBuf),
    Failed(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Held(path) => write!(
                f,
                "another pengvin is running this title on the same data folder (it holds {}); \
                 two would write one save",
                path.display()
            ),
            Refused::Failed(why) => f.write_str(why),
        }
    }
}

fn lock_instance(path: &std::path::Path) -> Result<std::fs::File, Refused> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| Refused::Failed(format!("{}: {e}", path.display())))?;
    // SAFETY: an advisory lock on our own open file.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        return Err(if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Refused::Held(path.to_owned())
        } else {
            Refused::Failed(format!("{}: {error}", path.display()))
        });
    }
    Ok(file)
}

/// console does when it suspends a title. The title's suspend routine waits
/// for a state that only its constrained routine brings about; called alone
/// it never returns.
fn constrain_then_suspend(constrain: &[Registration], suspend: &[Registration]) {
    for &(_, routine, context) in constrain.iter().chain(suspend) {
        // SAFETY: a routine the title registered, with its own context.
        unsafe { routine(1, context as *mut c_void) };
    }
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "RegisterAppStateChangeNotification" => {
            RegisterAppStateChangeNotification as *const () as usize
        }
        "UnregisterAppStateChangeNotification" => {
            UnregisterAppStateChangeNotification as *const () as usize
        }
        "RegisterAppConstrainedChangeNotification" => {
            RegisterAppConstrainedChangeNotification as *const () as usize
        }
        "UnregisterAppConstrainedChangeNotification" => {
            UnregisterAppConstrainedChangeNotification as *const () as usize
        }
        _ => return None,
    };
    Some(addr)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_second_instance_on_one_data_folder_is_refused_until_the_first_is_gone() {
        // A child forked while the lock is held holds it on after `drop(first)`.
        let _alone = crate::forks::alone();
        let dir = TempDir::new("psm-lock");
        let path = dir.0.join("instance.lock");
        let first = lock_instance(&path).unwrap();
        let refused = lock_instance(&path).unwrap_err();
        assert!(matches!(&refused, Refused::Held(held) if *held == path), "{refused:?}");
        drop(first);
        assert!(lock_instance(&path).is_ok(), "free once the first lets go");
    }

    #[test]
    fn a_relaunch_adopts_the_lock_it_inherits_and_no_other_file() {
        // A child forked while the lock is held holds it on after `drop(adopted)`.
        let _alone = crate::forks::alone();
        use std::os::fd::{AsRawFd, IntoRawFd};
        let dir = TempDir::new("psm-adopt");
        let path = dir.0.join("instance.lock");
        let other = dir.0.join("other.lock");
        std::fs::write(&other, b"").unwrap();
        let held = lock_instance(&path).unwrap().into_raw_fd();
        assert!(adopt_instance_lock(held, &other).is_none(), "another file");
        let adopted = adopt_instance_lock(held, &path).expect("the lock file");
        assert_eq!(adopted.as_raw_fd(), held);
        let flags = unsafe { libc::fcntl(held, libc::F_GETFD) };
        assert_eq!(
            flags & libc::FD_CLOEXEC,
            libc::FD_CLOEXEC,
            "nothing started later holds it"
        );
        assert!(
            lock_instance(&path).is_err(),
            "still locked: no window for a second pengvin"
        );
        drop(adopted);
        assert!(lock_instance(&path).is_ok());
        assert!(
            adopt_instance_lock(-1, &path).is_none(),
            "no such descriptor"
        );
    }

    static GOT: std::sync::OnceLock<std::sync::mpsc::SyncSender<libc::c_int>> =
        std::sync::OnceLock::new();

    fn got(sig: libc::c_int) {
        if let Some(tx) = GOT.get() {
            let _ = tx.try_send(sig);
        }
    }

    const SIGNAL_CHILD: &str = "PSM_SIGNAL_CHILD";

    // The handlers are process-wide and a second signal is fatal, so each test raises in its own process.
    fn in_own_process(name: &str) -> std::process::Output {
        let _forking = crate::forks::starting();
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([&format!("psm::tests::{name}"), "--exact", "--test-threads=1"])
            .env(SIGNAL_CHILD, "1")
            .output()
            .unwrap()
    }

    #[test]
    fn the_first_end_signal_reaches_the_thread_as_a_close() {
        if std::env::var_os(SIGNAL_CHILD).is_none() {
            let out = in_own_process("the_first_end_signal_reaches_the_thread_as_a_close");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}");
            return;
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        GOT.set(tx).unwrap();
        watch_end_signals(got).unwrap();
        // SAFETY: the handler is installed, so the signal does not end the test.
        unsafe { libc::raise(libc::SIGTERM) };
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(libc::SIGTERM));
    }

    #[test]
    fn a_second_end_signal_is_fatal() {
        if std::env::var_os(SIGNAL_CHILD).is_some() {
            watch_end_signals(|_| {}).unwrap();
            // SAFETY: the first is the handler's; the second takes the default action.
            unsafe {
                libc::raise(libc::SIGTERM);
                libc::raise(libc::SIGTERM);
            }
            std::process::exit(0);
        }
        use std::os::unix::process::ExitStatusExt;
        let status = in_own_process("a_second_end_signal_is_fatal").status;
        assert_eq!(status.signal(), Some(libc::SIGTERM), "{status:?}");
    }
}
