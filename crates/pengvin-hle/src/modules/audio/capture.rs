//! `dev.audio_capture`: records what the title plays, 48 kHz stereo 16-bit. The samples are taken
//! where the title's streams hand them to their sinks (`AudioSink::write_f32`), with each sink's
//! volume, so only our own sound is in the file and no sound server is needed. Stretches where
//! nothing was played are written as silence, so the file keeps real time.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use pengvin_probe::Mutex;

use super::sink::{AudioSink, AudioSpec, f32_to_i16, remap_channels_f32};

const RATE: u32 = 48_000;
const FRAME_BYTES: usize = 4;
const MAX_FRAMES: u64 = (u32::MAX as u64 - 36) / FRAME_BYTES as u64;
const QUEUE_FRAMES: u64 = RATE as u64 * 5;
/// A stream that is further behind the clock than this ran dry: its next samples start now.
const DRY: u64 = RATE as u64 / 50;

/// The streams mixed on one clock, counted in frames since the recording began.
#[derive(Default)]
struct Mix {
    /// Frames already in the file.
    written: u64,
    /// Stereo samples not yet in the file, from frame `written` on.
    pending: VecDeque<f32>,
    /// Where each sink's next samples go.
    next: HashMap<u64, u64>,
}

impl Mix {
    fn add(&mut self, sink: u64, now: u64, stereo: &[f32]) -> bool {
        let mut at = self.next.get(&sink).copied().unwrap_or(now);
        if at + DRY < now {
            at = now;
        }
        let at = at.max(self.written);
        if at - self.written + stereo.len() as u64 / 2 > QUEUE_FRAMES {
            return false;
        }
        let from = (at - self.written) as usize * 2;
        if self.pending.len() < from + stereo.len() {
            self.pending.resize(from + stereo.len(), 0.0);
        }
        for (to, sample) in self.pending.range_mut(from..).zip(stereo) {
            *to += sample;
        }
        self.next.insert(sink, at + stereo.len() as u64 / 2);
        true
    }

    /// The samples up to frame `until`, as the file takes them.
    fn take(&mut self, until: u64) -> Vec<u8> {
        let frames = until.min(MAX_FRAMES).saturating_sub(self.written).min(QUEUE_FRAMES);
        let mut bytes = Vec::with_capacity(frames as usize * FRAME_BYTES);
        for _ in 0..frames * 2 {
            let sample = self.pending.pop_front().unwrap_or(0.0);
            bytes.extend_from_slice(&f32_to_i16(sample).to_le_bytes());
        }
        self.written += frames;
        self.next.retain(|_, next| *next > self.written);
        bytes
    }
}

fn header(frames: u64) -> [u8; 44] {
    let data = (frames.min(MAX_FRAMES) * FRAME_BYTES as u64) as u32;
    let mut h = [0u8; 44];
    let fields: [(&[u8], usize); 11] = [
        (b"RIFF", 0),
        (&(36 + data).to_le_bytes(), 4),
        (b"WAVEfmt ", 8),
        (&16u32.to_le_bytes(), 16),
        (&1u16.to_le_bytes(), 20),
        (&2u16.to_le_bytes(), 22),
        (&RATE.to_le_bytes(), 24),
        (&(RATE * FRAME_BYTES as u32).to_le_bytes(), 28),
        (&(FRAME_BYTES as u16).to_le_bytes(), 32),
        (&16u16.to_le_bytes(), 34),
        (b"data", 36),
    ];
    for (bytes, at) in fields {
        h[at..at + bytes.len()].copy_from_slice(bytes);
    }
    h[40..].copy_from_slice(&data.to_le_bytes());
    h
}

/// Appends `bytes` and writes the sizes: the file is whole at any time, as runs end by being
/// killed.
fn append(file: &mut File, bytes: &[u8], frames: u64) -> io::Result<()> {
    let before = frames * FRAME_BYTES as u64 - bytes.len() as u64;
    file.seek(SeekFrom::Start(44 + before))?;
    file.write_all(bytes)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&header(frames))
}

struct Recorder {
    began: Instant,
    mix: Mutex<Option<Mix>>,
}

impl Recorder {
    fn now(&self) -> u64 {
        (self.began.elapsed().as_micros() * u128::from(RATE) / 1_000_000) as u64
    }
}

static RECORDER: OnceLock<Recorder> = OnceLock::new();

/// Starts recording to `path`. Before this, and on a second call, nothing changes.
pub fn start(path: PathBuf) {
    let mut first = false;
    let recorder = RECORDER.get_or_init(|| {
        first = true;
        Recorder {
            began: Instant::now(),
            mix: Mutex::new(Some(Mix::default())),
        }
    });
    if !first {
        return;
    }
    let write = move || {
        let result = recorder.record(&path);
        recorder.stop();
        if let Err(error) = result {
            tracing::warn!(%error, "audio capture stopped");
        }
    };
    if let Err(error) = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "pengvin audio capture", 0, write) {
        recorder.stop();
        tracing::warn!(%error, "audio capture not started");
    }
}

impl Recorder {
    fn stop(&self) {
        *self.mix.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn record(&self, path: &std::path::Path) -> io::Result<()> {
        let mut file = File::create_new(path)?;
        append(&mut file, &[], 0)?;
        tracing::info!(path = %path.display(), "recording the title's audio");
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let (bytes, frames) = {
                let mut slot = self.mix.lock().unwrap_or_else(|e| e.into_inner());
                let Some(mix) = slot.as_mut() else { return Ok(()) };
                (mix.take(self.now()), mix.written)
            };
            append(&mut file, &bytes, frames)?;
            if frames == MAX_FRAMES {
                tracing::warn!("audio capture reached the WAV size limit");
                return Ok(());
            }
        }
    }
}

/// Records the frames the sink accepted, at its volume.
pub(super) fn played(sink: &AudioSink, spec: AudioSpec, interleaved: &[f32]) {
    let Some(recorder) = RECORDER.get() else {
        return;
    };
    if spec.sample_rate != RATE {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(rate = spec.sample_rate, "audio capture: a stream that is not 48 kHz is left out");
        });
        return;
    }
    let mut slot = recorder.mix.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mix) = slot.as_mut() else { return };
    let mut stereo = vec![0.0; interleaved.len() / usize::from(spec.channels) * 2];
    remap_channels_f32(interleaved, spec.channels, &mut stereo, 2);
    super::sink::apply_volume_and_mute(&mut stereo, sink.volume(), sink.is_muted());
    if !mix.add(sink.id(), recorder.now(), &stereo) {
        *slot = None;
        tracing::warn!("audio capture stopped: more than five seconds of audio queued");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(bytes: &[u8]) -> Vec<i16> {
        bytes
            .as_chunks::<2>().0.iter().copied()
            .map(i16::from_le_bytes)
            .collect()
    }

    #[test]
    fn two_streams_are_mixed_and_a_dry_one_leaves_silence() {
        let mut mix = Mix::default();
        mix.add(1, 0, &[0.25; 4]);
        mix.add(2, 0, &[0.25; 2]);
        // Frames the first sink queues ahead of the clock follow its earlier ones.
        mix.add(1, 0, &[0.25; 2]);
        let first = samples(&mix.take(3));
        let (half, quarter) = (f32_to_i16(0.5), f32_to_i16(0.25));
        assert_eq!(first, [half, half, quarter, quarter, quarter, quarter]);
        // After a stretch with nothing to play, samples start at the clock again.
        mix.add(1, 3 + 2 * DRY, &[0.25; 2]);
        let rest = samples(&mix.take(4 + 2 * DRY));
        assert_eq!(rest.len(), (1 + 2 * DRY) as usize * 2);
        assert!(rest[..rest.len() - 2].iter().all(|&s| s == 0));
        assert_eq!(rest[rest.len() - 2..], [quarter, quarter]);
    }

    #[test]
    fn the_file_is_whole_after_each_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.wav");
        let mut file = File::create_new(&path).unwrap();
        for (samples, frames, data) in [(&[1; 8][..], 2, 8u32), (&[2; 4][..], 3, 12)] {
            append(&mut file, samples, frames).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(bytes.len(), 44 + data as usize);
            assert_eq!(&bytes[..4], b"RIFF");
            assert_eq!(&bytes[4..8], &(36 + data).to_le_bytes());
            assert_eq!(&bytes[8..16], b"WAVEfmt ");
            assert_eq!(&bytes[20..24], &[1, 0, 2, 0]);
            assert_eq!(&bytes[24..28], &48000u32.to_le_bytes());
            assert_eq!(&bytes[32..36], &[4, 0, 16, 0]);
            assert_eq!(&bytes[36..40], b"data");
            assert_eq!(&bytes[40..44], &data.to_le_bytes());
        }
        assert_eq!(&std::fs::read(path).unwrap()[44..], &[1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2]);
    }

    #[test]
    fn a_stalled_writer_cannot_grow_the_queue_and_riff_ends_on_a_whole_frame() {
        let mut mix = Mix::default();
        assert!(!mix.add(1, 10 * u64::from(RATE), &[1.0, 1.0]));
        assert!(mix.pending.is_empty());
        mix.written = MAX_FRAMES - 1;
        assert_eq!(mix.take(u64::MAX).len(), 4);
        assert!(mix.take(u64::MAX).is_empty());
        let h = header(mix.written);
        assert_eq!(&h[4..8], &0xffff_fffcu32.to_le_bytes());
        assert_eq!(&h[40..44], &0xffff_ffd8u32.to_le_bytes());
    }
}
