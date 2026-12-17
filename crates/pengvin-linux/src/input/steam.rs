use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::pad::Found;
use crate::thread::{self, Class};

const HIDIOCGRAWINFO: u64 = 0x8008_4803;
const HIDIOCSFEATURE_64: u64 = 0xc040_4806;
const MODE_INTERVAL: Duration = Duration::from_secs(3);
const RUMBLE_INTERVAL: Duration = Duration::from_millis(40);

#[derive(Clone, Copy)]
pub struct Report {
    pub buttons: u32,
    pub triggers: [i16; 2],
    pub sticks: [i16; 4],
}

impl Report {
    fn parse(data: &[u8]) -> Option<Self> {
        match (data.first()?, data.len()) {
            (0x42, 54) | (0x45 | 0x47, 46) => {}
            _ => return None,
        }
        let axis = |i| i16::from_le_bytes([data[i], data[i + 1]]);
        Some(Self {
            buttons: u32::from_le_bytes(data[2..6].try_into().unwrap()),
            triggers: [axis(6), axis(8)],
            sticks: [axis(10), axis(12), axis(14), axis(16)],
        })
    }
}

pub struct Controller {
    pub node: PathBuf,
    input: File,
    last: Option<Report>,
    received: Instant,
    motors: Arc<AtomicU32>,
    changed: SyncSender<()>,
    worker: JoinHandle<()>,
}

impl Controller {
    pub fn open(found: &Found) -> io::Result<Self> {
        let node = found.steam_client().ok_or(io::ErrorKind::NotFound)?;
        let input = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(node)?;
        let mut id = [0u16; 4];
        if unsafe { libc::ioctl(input.as_raw_fd(), HIDIOCGRAWINFO, id.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if id != [found.bus, 0, found.vendor, found.product] {
            return Err(io::ErrorKind::NotFound.into());
        }
        let output = input.try_clone()?;
        let (changed, rx) = mpsc::sync_channel(1);
        let motors = Arc::new(AtomicU32::new(0));
        let levels = Arc::clone(&motors);
        let worker = thread::spawn(Class::Io, "pengvin-steam", 0, move || {
            drive(output, rx, &levels);
        })?;
        Ok(Self {
            node: node.to_owned(),
            input,
            last: None,
            received: Instant::now(),
            motors,
            changed,
            worker,
        })
    }

    pub fn state(&mut self) -> io::Result<Option<Report>> {
        if self.worker.is_finished() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let mut buf = [0u8; 64];
        for _ in 0..64 {
            let len = match self.input.read(&mut buf) {
                Ok(0) => return Err(io::ErrorKind::NotConnected.into()),
                Ok(len) => len,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if matches!(&buf[..len], [0x79 | 0x46, 1]) {
                return Err(io::ErrorKind::NotConnected.into());
            }
            if let Some(report) = Report::parse(&buf[..len]) {
                self.last = Some(report);
                self.received = Instant::now();
            }
        }
        let age = self.received.elapsed();
        if age > Duration::from_secs(2) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if age > Duration::from_millis(250) && self.last.take().is_some() {
            self.rumble(0, 0);
        }
        Ok(self.last)
    }

    pub fn rumble(&self, low: u16, high: u16) {
        let levels = u32::from(low) | (u32::from(high) << 16);
        if self.motors.swap(levels, Ordering::Relaxed) != levels {
            let _ = self.changed.try_send(());
        }
    }
}

fn drive(mut output: File, changed: Receiver<()>, motors: &AtomicU32) {
    const SET_SETTINGS: u8 = 0x87;
    const LIZARD_MODE: u8 = 9;
    const HAPTIC_RUMBLE: u8 = 0x80;
    let mut gamepad = [0u8; 64];
    gamepad[..6].copy_from_slice(&[1, SET_SETTINGS, 3, LIZARD_MODE, 0, 0]);
    let mut refresh = Instant::now();
    let mut vibrating = false;
    let mut can_rumble = true;
    loop {
        let now = Instant::now();
        if now >= refresh {
            if unsafe { libc::ioctl(output.as_raw_fd(), HIDIOCSFEATURE_64, gamepad.as_ptr()) } != 64
            {
                return;
            }
            refresh = now + MODE_INTERVAL;
        }
        let [ll, lh, hl, hh] = motors.load(Ordering::Relaxed).to_le_bytes();
        let active = ll | lh | hl | hh != 0;
        if can_rumble && (active || vibrating) {
            let packet = [HAPTIC_RUMBLE, 0, 0, 0, ll, lh, 0, hl, hh, 0];
            if let Err(e) = output.write(&packet) {
                can_rumble = matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                );
            }
        }
        vibrating = active && can_rumble;
        let mut wait = refresh.saturating_duration_since(Instant::now());
        if vibrating {
            wait = wait.min(RUMBLE_INTERVAL);
        }
        if let Err(RecvTimeoutError::Disconnected) = changed.recv_timeout(wait) {
            return;
        }
    }
}
