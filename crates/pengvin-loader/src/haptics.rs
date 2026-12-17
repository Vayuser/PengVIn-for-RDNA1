use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pengvin_linux::input::audio::{Backend, Player, usb_card};

/// The mixer's per-group output step (title offset) and its first 17 bytes
/// (`push rsi; push rdi; push rbx; sub rsp, 0xa0; mov rsi, [rcx+0x7b0]`, all
/// position independent).
const OUTPUT_STEP: usize = 0x4e5_9960;
const OUTPUT_PROLOGUE: [u8; 17] = [
    0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xa0, 0x00, 0x00, 0x00, 0x48, 0x8b, 0xb1, 0xb0, 0x07, 0x00,
    0x00,
];
/// The mix group manager (a pointer, title offset) and the `PadHaptics`
/// group's index (u16, a field of the audio engine object at 0x14aa31d00).
const MANAGER: usize = 0xa92_4088;
const PAD_HAPTICS_ID: usize = 0xaa3_6944;
const GROUP_COUNT: usize = 0x14;
const GROUPS: usize = 0x18;
const GROUP_SIZE: usize = 0x820;
const GROUP_BUFFERS: usize = 0x670;
const GROUP_CHANNELS: usize = 0x7d0;

const FRAME: usize = 256;
const RATE: u32 = 48_000;
const RING: usize = 4096;
const BACKLOG: usize = 2048;
const GAIN_DB: f32 = 8.0;

static IMAGE: AtomicUsize = AtomicUsize::new(0);
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);

struct Ring {
    data: Box<[[f32; 2]]>,
    start: usize,
    len: usize,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            data: vec![[0.0; 2]; capacity].into_boxed_slice(),
            start: 0,
            len: 0,
        }
    }

    fn push(&mut self, left: &[f32], right: &[f32]) {
        let cap = self.data.len();
        for (&l, &r) in left.iter().zip(right) {
            if self.len == cap {
                self.start = (self.start + 1) % cap;
                self.len -= 1;
            }
            self.data[(self.start + self.len) % cap] = [l, r];
            self.len += 1;
        }
    }

    fn pop_into(&mut self, out: &mut [[f32; 2]]) -> usize {
        let n = out.len().min(self.len);
        let cap = self.data.len();
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = self.data[(self.start + i) % cap];
        }
        self.start = (self.start + n) % cap;
        self.len -= n;
        n
    }

    fn trim(&mut self, max: usize) {
        if self.len > max {
            let extra = self.len - max;
            self.start = (self.start + extra) % self.data.len();
            self.len = max;
        }
    }

    fn clear(&mut self) {
        self.start = 0;
        self.len = 0;
    }
}

static RING_STATE: Mutex<Option<Ring>> = Mutex::new(None);
static SPEAKER_RING: Mutex<Option<Ring>> = Mutex::new(None);
static SPEAKER: AtomicBool = AtomicBool::new(false);
static PLAYING: AtomicBool = AtomicBool::new(false);

fn lock() -> pengvin_probe::MutexGuard<'static, Option<Ring>> {
    RING_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_speaker() -> pengvin_probe::MutexGuard<'static, Option<Ring>> {
    SPEAKER_RING.lock().unwrap_or_else(|e| e.into_inner())
}

fn interleave(frames: &[[f32; 2]], speaker: &[[f32; 2]], gain: f32, out: &mut [[f32; 4]]) {
    out.fill([0.0; 4]);
    for (frame, o) in frames.iter().zip(&mut *out) {
        o[2] = (frame[0] * gain).clamp(-1.0, 1.0);
        o[3] = (frame[1] * gain).clamp(-1.0, 1.0);
    }
    for (frame, o) in speaker.iter().zip(out) {
        o[0] = frame[0].clamp(-1.0, 1.0);
        o[1] = frame[1].clamp(-1.0, 1.0);
    }
}

/// # Safety
/// The title's image is mapped at `base`.
unsafe fn pad_haptics_group(base: usize) -> Option<usize> {
    // SAFETY: globals of the mapped image; the manager and its groups are the
    // title's, alive while its mixer runs.
    unsafe {
        let manager = std::ptr::read_volatile((base + MANAGER) as *const usize);
        if manager == 0 {
            return None;
        }
        let id = std::ptr::read_volatile((base + PAD_HAPTICS_ID) as *const u16);
        let count = std::ptr::read_volatile((manager + GROUP_COUNT) as *const u32);
        let groups = std::ptr::read_volatile((manager + GROUPS) as *const usize);
        (id != 0xffff && u32::from(id) < count && groups != 0)
            .then(|| groups + usize::from(id) * GROUP_SIZE)
    }
}

unsafe extern "win64" fn output_step(group: usize) {
    let base = IMAGE.load(Ordering::Relaxed);
    // SAFETY: the title's group, on its mixer thread, after the frame's mix and effects.
    unsafe {
        if PLAYING.load(Ordering::Acquire) {
            if pad_haptics_group(base) == Some(group) {
                take(group, &RING_STATE);
            } else if SPEAKER.load(Ordering::Relaxed) && crate::pad_speaker::group() == Some(group)
            {
                take(group, &SPEAKER_RING);
            }
        }
        let original = TRAMPOLINE.load(Ordering::Relaxed);
        std::mem::transmute::<usize, unsafe extern "win64" fn(usize)>(original)(group);
    }
}

/// # Safety
/// `group` is the title's `PadHaptics` or "Pad" group, during its output step.
unsafe fn take(group: usize, ring: &Mutex<Option<Ring>>) {
    // SAFETY: fields of the title's group; its buffers hold FRAME floats each.
    unsafe {
        let channels = std::ptr::read_volatile((group + GROUP_CHANNELS) as *const u32) as usize;
        let buffers = (group + GROUP_BUFFERS) as *const *const f32;
        if channels == 0 {
            return;
        }
        let left = *buffers;
        let right = if channels >= 2 { *buffers.add(1) } else { left };
        if left.is_null() || right.is_null() {
            return;
        }
        let left = std::slice::from_raw_parts(left, FRAME);
        let right = std::slice::from_raw_parts(right, FRAME);
        let mut ring = ring.lock().unwrap_or_else(|e| e.into_inner());
        if PLAYING.load(Ordering::Acquire)
            && let Some(ring) = ring.as_mut()
        {
            ring.push(left, right);
        }
    }
}

/// # Safety
/// The retail image at `base` is mapped for `size` bytes and has yet to run.
pub unsafe fn install_asked(base: usize, size: usize) {
    if OUTPUT_STEP + OUTPUT_PROLOGUE.len() > size || PAD_HAPTICS_ID + 2 > size {
        return;
    }
    let at = base + OUTPUT_STEP;
    // SAFETY: the prologue is inside the mapped image.
    let found = unsafe { (at as *const [u8; OUTPUT_PROLOGUE.len()]).read() };
    if found != OUTPUT_PROLOGUE {
        tracing::warn!("haptics: unexpected title mixer prologue");
        return;
    }
    let mut code = OUTPUT_PROLOGUE.to_vec();
    code.extend(crate::near::absolute_jump(at + OUTPUT_PROLOGUE.len()));
    let trampoline = match pengvin_linux::mem::code(&code) {
        Ok(code) => code,
        Err(error) => {
            tracing::warn!(%error, "haptics: could not build the mixer trampoline");
            return;
        }
    };
    TRAMPOLINE.store(trampoline.as_ptr() as usize, Ordering::Relaxed);
    IMAGE.store(base, Ordering::Relaxed);
    let target = crate::near::absolute_jump(output_step as *const () as usize);
    // SAFETY: the verified prologue is idle and the continuation is ready.
    if let Err(error) = unsafe {
        pengvin_linux::mem::patch(at, found.len(), |bytes| {
            bytes.fill(0x90);
            bytes[..target.len()].copy_from_slice(&target);
        })
    } {
        tracing::warn!(%error, "haptics: could not patch the title mixer");
        return;
    }
    // SAFETY: this is the same mapped and idle image.
    let speaker = unsafe { crate::pad_speaker::install(base, size) };
    // With the Pad output never active, the title's speaker voices take the main mix, as they
    // do with no DualSense plugged in.
    let speaker = speaker && !crate::settings::settings().pad_speaker_off;
    SPEAKER.store(speaker, Ordering::Relaxed);
    *lock() = Some(Ring::new(RING));
    *lock_speaker() = speaker.then(|| Ring::new(RING));
    if let Err(error) = pengvin_linux::thread::spawn(
        pengvin_linux::thread::Class::Audio,
        "pengvin-haptics",
        0,
        play,
    ) {
        tracing::warn!(%error, "haptics: USB audio thread failed to start");
    }
}

fn primary_card() -> Option<u32> {
    let pad = crate::sony_pad::primary(false)?;
    usb_card(std::path::Path::new("/sys"), &pad)
}

fn play() {
    let backend = match Backend::load() {
        Ok(backend) => backend,
        Err(error) => {
            tracing::warn!(%error, "haptics: could not load the audio backend");
            return;
        }
    };
    let gain = 10f32.powf(GAIN_DB / 20.0);
    let mut previous = String::new();
    loop {
        match connect(&backend) {
            Ok((card, mut player)) => {
                previous.clear();
                let result = play_on(card, &mut player, gain);
                crate::pad_speaker::set_output_active(false);
                PLAYING.store(false, Ordering::Release);
                for ring in [lock(), lock_speaker()]
                    .iter_mut()
                    .filter_map(|ring| ring.as_mut())
                {
                    ring.clear();
                }
                tracing::info!(?result, card, "haptics: controller audio stopped");
            }
            Err(error) => {
                let why = error.to_string();
                if previous != why {
                    tracing::info!(%why, "haptics: waiting for controller audio");
                    previous = why;
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn connect(backend: &Backend) -> std::io::Result<(u32, Player<'_>)> {
    let card =
        primary_card().ok_or_else(|| std::io::Error::other("no wired DualSense audio card"))?;
    let player = Player::open(backend, card, RATE)?.ok_or_else(|| {
        std::io::Error::other("no four-channel sink for the DualSense audio card")
    })?;
    Ok((card, player))
}

fn play_on(card: u32, player: &mut Player<'_>, gain: f32) -> std::io::Result<()> {
    let (mut haptic, mut speaker) = ([[0.0; 2]; FRAME], [[0.0; 2]; FRAME]);
    let mut buffer = [[0.0; 4]; FRAME];
    let mut next_scan = Instant::now() + Duration::from_secs(1);
    loop {
        let written = player.play(&mut buffer, |out| {
            let want = out.len();
            let h = drain(lock().as_mut(), &mut haptic[..want]);
            let s = drain(lock_speaker().as_mut(), &mut speaker[..want]);
            interleave(&haptic[..h], &speaker[..s], gain, out);
        })?;
        if !PLAYING.swap(true, Ordering::AcqRel) {
            let speaker = SPEAKER.load(Ordering::Relaxed);
            crate::pad_speaker::set_output_active(speaker);
            tracing::info!(
                card,
                speaker,
                gain,
                "haptics: playing on the four-channel USB sink"
            );
        }
        if Instant::now() >= next_scan {
            if primary_card() != Some(card) {
                return Ok(());
            }
            next_scan = Instant::now() + Duration::from_secs(1);
        }
        if written == 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn drain(ring: Option<&mut Ring>, out: &mut [[f32; 2]]) -> usize {
    ring.map_or(0, |ring| {
        ring.trim(BACKLOG);
        ring.pop_into(out)
    })
}
