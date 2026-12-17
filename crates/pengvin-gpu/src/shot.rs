//! A scene's named shot: the planes of the frame shown when the scene asked, composed as presented and
//! written as a PNG. The scene goes on only once the file is written (or it is lost), so its next step
//! never runs before the picture exists.

use std::path::{Path, PathBuf};

use pengvin_loader::route::scene::SHOTS;

use crate::d3d12x::backend::VkSemaphore;
use crate::vk::Plane;
use crate::vk::ffi::VkExtent2D;

/// What a present hands over for a shot asked: the file, and the planes it shows.
pub(crate) fn wanted<'a>(planes: &[Plane<'a>]) -> Option<(PathBuf, Vec<Plane<'a>>)> {
    SHOTS.wanted().map(|path| (path, planes.to_vec()))
}

/// Reads the planes back once `waits` pass and writes them to `path`; says how it went to the scene either way.
pub(crate) fn take(path: PathBuf, planes: &[Plane<'_>], waits: Option<&[(VkSemaphore, u64)]>) {
    let Some(waits) = waits else {
        SHOTS.taken(Err("the frame was not submitted".into()));
        return;
    };
    // The title's first plane is its picture; the others (its interface) are laid over it.
    let Some(first) = planes.first() else {
        SHOTS.taken(Err("no plane shown".into()));
        return;
    };
    let extent = VkExtent2D { width: first.image.desc.width, height: first.image.desc.height };
    let done = Box::new(move |width: u32, height: u32, rgba: &[u8]| {
        let written = write(&path, width, height, rgba).map(|()| path.clone()).map_err(|error| format!("{}: {error}", path.display()));
        match &written {
            Ok(path) => tracing::info!(path = %path.display(), width, height, "shot: written"),
            Err(why) => tracing::warn!(%why, "shot: not written"),
        }
        SHOTS.taken(written);
    });
    if let Err(why) = crate::d3d12x::capture::read_planes(planes, extent, waits, done) {
        SHOTS.taken(Err(format!("the frame was not read: {why}")));
    }
}

/// Written beside and moved over, so a reader never sees half a picture.
fn write(path: &Path, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let partial = path.with_extension("png.partial");
    std::fs::write(&partial, png(width, height, rgba))?;
    std::fs::rename(&partial, path)
}

/// An 8-bit RGB PNG of `width` by `height` RGBA pixels, rows top down; the alpha is dropped.
pub(crate) fn png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    use libdeflater::{CompressionLvl, Compressor, crc32};

    fn chunk(output: &mut Vec<u8>, kind: &[u8; 4], bytes: &[u8]) {
        output.extend((bytes.len() as u32).to_be_bytes());
        let start = output.len();
        output.extend(kind);
        output.extend(bytes);
        output.extend(crc32(&output[start..]).to_be_bytes());
    }

    let mut output = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::with_capacity(13);
    header.extend(width.to_be_bytes());
    header.extend(height.to_be_bytes());
    header.extend([8, 2, 0, 0, 0]);
    chunk(&mut output, b"IHDR", &header);
    let row = width as usize * 4;
    let mut raw = Vec::with_capacity((width as usize * 3 + 1) * height as usize);
    for pixels in rgba.chunks_exact(row.max(1)).take(height as usize) {
        raw.push(0);
        for pixel in pixels.as_chunks::<4>().0 {
            raw.extend(&pixel[..3]);
        }
    }
    let mut compressor = Compressor::new(CompressionLvl::default());
    let mut compressed = vec![0; compressor.zlib_compress_bound(raw.len())];
    let length = compressor.zlib_compress(&raw, &mut compressed).expect("a buffer of the compressor's own bound");
    chunk(&mut output, b"IDAT", &compressed[..length]);
    chunk(&mut output, b"IEND", &[]);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The chunks of a PNG, their CRCs checked.
    fn chunks(png: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let mut chunks = Vec::new();
        let mut at = 8;
        while at < png.len() {
            let length = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = png[at + 4..at + 8].try_into().unwrap();
            let body = png[at + 8..at + 8 + length].to_vec();
            let crc = u32::from_be_bytes(png[at + 8 + length..at + 12 + length].try_into().unwrap());
            assert_eq!(crc, libdeflater::crc32(&png[at + 4..at + 8 + length]), "{:?}", std::str::from_utf8(&kind));
            chunks.push((kind, body));
            at += 12 + length;
        }
        chunks
    }

    #[test]
    fn a_shot_is_an_rgb_png_of_the_pixels_rows_top_down() {
        // 3 by 2: odd width, so a row's stride is not a multiple of anything convenient.
        let rgba: Vec<u8> = (0..3 * 2).flat_map(|i| [i * 10, i * 10 + 1, i * 10 + 2, 255]).collect();
        let chunks = chunks(&png(3, 2, &rgba));
        let kinds: Vec<&[u8; 4]> = chunks.iter().map(|(kind, _)| kind).collect();
        assert_eq!(kinds, [b"IHDR", b"IDAT", b"IEND"]);
        assert_eq!(chunks[0].1, [0, 0, 0, 3, 0, 0, 0, 2, 8, 2, 0, 0, 0]);
        let mut raw = vec![0; 2 * (1 + 3 * 3)];
        let inflated = libdeflater::Decompressor::new().zlib_decompress(&chunks[1].1, &mut raw).unwrap();
        assert_eq!(inflated, raw.len());
        assert_eq!(raw, [0, 0, 1, 2, 10, 11, 12, 20, 21, 22, 0, 30, 31, 32, 40, 41, 42, 50, 51, 52]);
    }

    #[test]
    fn a_shot_replaces_the_file_whole() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("deep/dock.png");
        write(&path, 1, 1, &[1, 2, 3, 4]).unwrap();
        write(&path, 1, 1, &[5, 6, 7, 8]).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), png(1, 1, &[5, 6, 7, 8]));
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["dock.png"]);
    }
}
