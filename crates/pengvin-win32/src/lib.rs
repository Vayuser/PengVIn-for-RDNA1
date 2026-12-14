pub mod owner;

pub use owner::{Slice, claims, owner};


pub mod apc;
pub mod avrt;
pub mod com;
pub mod crt;
pub mod fs;
pub mod keys;
pub mod loader;
pub mod media;
pub mod printf;
pub mod psm;
pub mod settings;
pub mod stdio;
pub mod stubs;
pub mod sync;
pub mod thread;
pub mod time;
pub mod ucrt;
pub mod version;
pub mod vk_thunk;
pub mod watch;
pub mod wayland;
pub mod window;
pub mod winmem;
pub mod winsock;
pub mod x11;
pub mod xaudio2;

/// A child holds every descriptor of this test process from its fork until it execs or exits, and
/// one without `O_CLOEXEC` past its exec too. Tests that start a process take [`forks::starting`];
/// tests that a child holding one of their descriptors breaks (a pipe's end of file, a released
/// lock) take [`forks::alone`], so no child exists while they run.
#[cfg(test)]
pub(crate) mod forks {
    use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

    static FORKS: RwLock<()> = RwLock::new(());

    pub(crate) fn starting() -> RwLockReadGuard<'static, ()> {
        FORKS.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn alone() -> RwLockWriteGuard<'static, ()> {
        FORKS.write().unwrap_or_else(|e| e.into_inner())
    }
}
