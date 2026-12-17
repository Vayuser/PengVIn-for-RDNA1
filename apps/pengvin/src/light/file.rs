use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use libdeflater::{CompressionLvl, Compressor, Decompressor};

use super::{Capture, FRAMES, STAMPS, WINDOWS};

const MAGIC: &[u8; 8] = b"PVLIGHT1";
const AUTO: usize = 4 << 20;
const MANUAL: usize = 16 << 20;
const RAW: usize = 24 << 20;
const RETAIN: u64 = 128 << 20;

fn folder() -> PathBuf {
    pengvin_core::paths::state_home().join("captures")
}

pub fn list() -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(folder())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|item| {
            let path = item.path();
            let name = path.file_stem()?.to_str()?.strip_prefix("play-")?;
            let mut parts = name.split('-');
            if path.extension()? != "pvlight"
                || parts.next()?.len() != 8
                || parts.next()?.len() != 6
                || parts.next()?.parse::<u32>().is_err()
                || parts.next()?.parse::<u64>().is_err()
                || parts.next().is_some()
                || !name.bytes().all(|b| b.is_ascii_digit() || b == b'-')
                || !item.file_type().ok()?.is_file()
            {
                return None;
            }
            Some((item.metadata().ok()?.modified().ok()?, path))
        })
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    files.into_iter().map(|(_, path)| path).collect()
}

fn encode(clip: &mut Capture) -> Result<Vec<u8>> {
    let limit = if clip.trigger_us.is_some() {
        MANUAL
    } else {
        AUTO
    };
    let mut out = Vec::new();
    let mut compressor = Compressor::new(CompressionLvl::new(3).expect("level 3"));
    for stride in [1, 2, 4, 8, 16, 32, 64, 128, 256, 512] {
        if stride > 1 {
            clip.reduced = true;
            for (i, frame) in clip.frames.iter_mut().enumerate() {
                if i % stride != 0 {
                    frame.timing = None;
                }
            }
            let mut i = 0;
            clip.gpu.retain(|_| {
                i += 1;
                i % 2 == 1
            });
        }
        let raw = serde_json::to_vec(clip)?;
        if raw.len() > RAW {
            continue;
        }
        out.resize(limit.min(compressor.zlib_compress_bound(raw.len()) + 12), 0);
        out[..8].copy_from_slice(MAGIC);
        if let Ok(n) = compressor.zlib_compress(&raw, &mut out[12..]) {
            out[8..12].copy_from_slice(&(raw.len() as u32).to_le_bytes());
            out.truncate(n + 12);
            return Ok(out);
        }
    }
    anyhow::bail!("Capture exceeds its size limit")
}

pub(super) fn open(path: &Path) -> Result<Capture> {
    let mut bytes = Vec::new();
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected a capture file");
    file.take((MANUAL + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(
        (12..=MANUAL).contains(&bytes.len()) && bytes.starts_with(MAGIC),
        "Not a supported .pvlight capture"
    );
    let len = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
    ensure!(len <= RAW, "Capture is too large");
    let mut raw = vec![0; len];
    ensure!(
        Decompressor::new().zlib_decompress(&bytes[12..], &mut raw) == Ok(len),
        "Damaged capture"
    );
    let clip: Capture = serde_json::from_slice(&raw)?;
    ensure!(
        clip.frames.len() <= FRAMES
            && clip.gpu.len() <= STAMPS
            && clip.samples.len() <= 128
            && clip.losses.len() <= 512
            && clip.session.len() <= WINDOWS
            && clip.frames.iter().map(|f| f.at_us).is_sorted(),
        "Invalid performance timeline"
    );
    Ok(clip)
}

fn write(clip: &mut Capture, path: &Path, replace: bool) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(&encode(clip)?)?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}

pub(super) fn export(clip: &Capture, path: &Path) -> Result<()> {
    write(&mut clip.clone(), path, true)
}

pub(super) fn save(run: &str, mut clip: Capture) -> Result<PathBuf> {
    let folder = folder();
    fs::create_dir_all(&folder)?;
    let stamp = clip.trigger_us.unwrap_or(0);
    let path = folder.join(format!("play-{run}-{stamp}.pvlight"));
    write(&mut clip, &path, false)?;
    let mut total = path.metadata()?.len();
    for old in list() {
        if old == path {
            continue;
        }
        let Ok(metadata) = old.symlink_metadata() else {
            continue;
        };
        total = total.saturating_add(metadata.len());
        if total > RETAIN
            && let Err(error) = fs::remove_file(old)
        {
            tracing::warn!(%error, "could not remove an old performance capture");
        }
    }
    Ok(path)
}
