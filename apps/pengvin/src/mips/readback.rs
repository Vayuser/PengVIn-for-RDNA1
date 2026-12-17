use std::sync::atomic::Ordering;

use super::*;

fn tls_block(t: &At, site: u64) -> Done<usize> {
    (t.tls_block)().ok_or(Unreached {
        at: site,
        what: "the calling thread has no block of the title's static TLS",
        refused: None,
    })
}

fn tls_ready(t: &At, site: u64) -> Done<()> {
    let block = tls_block(t, site)?;
    // SAFETY: the thread's block; `sub_1455DB994()`.
    unsafe {
        if get::<u8>(block + 8) == 0 {
            t.call0(t.m.calls.tls_init);
        }
    }
    Ok(())
}

/// In place of `tex_hashed_texture_readback_once_q()` 0x123730.
pub(super) extern "win64" fn readback_once() -> u64 {
    stop(readback_once_with(at()));
    0
}

fn readback_once_with(t: &At) -> Done<()> {
    let g = &t.m.globals;
    // SAFETY: the title's globals, dictionary, texture and readback item; the table of texels is
    // the title's (16 bytes each).
    unsafe {
        if get::<u8>(t.g(g.readback_done)) != 0 {
            return Ok(());
        }
        let dictionary = u64::from(get::<u32>(t.g(g.readback_dict)));
        // 0x12389D
        if t.call1(t.m.calls.dict_ready, dictionary) as u8 == 0 {
            return Ok(());
        }
        let texture = t.call2(t.m.calls.texture_by_hash, dictionary, g.readback_hash);
        put::<u64>(t.g(g.readback_texture), texture);
        if texture == 0 {
            return Ok(());
        }
        let handle = memory(texture);
        if !streamed::is_handle(handle) {
            warn(Warn::Reader, || {
                format!("the CPU reader's texture's memory is no handle ({handle:#x})")
            });
            return Ok(());
        }
        if (t.layer.kind)(handle).is_none() {
            (t.layer.note)(Note::StaleAtReader(Reader::ReadbackOnce));
        } else if !locked(&t.state.cpu_read).contains(&handle) {
            (t.layer.note)(Note::NotForReader(Reader::ReadbackOnce));
            warn(Warn::Reader, || {
                format!("the CPU reader's texture's handle {handle:#x} was not handed out for it")
            });
        }
        let not_yet = || {
            if t.state.no_image.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::debug!(
                    "mips: the CPU reader's texture has no level 0 read back yet; it is asked \
                     again at the next call"
                );
            }
        };
        if (t.layer.shown)(handle) != Some(0) {
            not_yet();
            return Ok(());
        }
        let image = match (t.layer.try_level)(handle, 0, 0) {
            Ok(Some(image)) => image,
            Ok(None) => {
                not_yet();
                return Ok(());
            }
            Err(why) => {
                warn(Warn::Reader, || {
                    format!(
                        "the CPU reader's texture at handle {handle:#x} has no level 0 read back \
                         ({why}): asked again at the next call"
                    )
                });
                return Ok(());
            }
        };
        // 0x1238D4
        let item = t.call1(t.m.calls.readback_item, texture) as usize;
        put::<u64>(t.g(g.readback_item), item as u64);
        if item == 0 {
            return Ok(());
        }
        // 0x1238EB
        tls_ready(t, 0x12_38EB)?;
        let (width, height) = (
            u32::from(get::<u16>(item + 8)),
            u32::from(get::<u16>(item + 0xA)),
        );
        let depth = if get::<u8>(item + 0xE) == 3 {
            u32::from(get::<u16>(item + 0xC)).max(1)
        } else {
            1
        };
        let format = get::<u8>(item + 0xF);
        let layout: Option<(u32, u32, u64, u64)> = if loaded::block_format(format) {
            let block =
                (2 * t.call1(t.m.calls.bits_per_element, u64::from(format)) as u32) & 0x1FFF_FFFE;
            let (wide, high) = (((width + 3) & !3) >> 2, ((height + 3) & !3) >> 2);
            let row = block.wrapping_mul(wide);
            Some((row, high, u64::from(row), u64::from(row) * u64::from(high)))
        } else {
            let object = get::<usize>(item + 0x38);
            if object != 0
                && get::<usize>(get::<usize>(object) + 24) == t.f(t.m.calls.linear_offset)
            {
                let row = get::<u32>(object + 48).wrapping_mul(width);
                Some((
                    row,
                    height,
                    u64::from(get::<u32>(object + 32)),
                    u64::from(get::<u32>(object + 36)),
                ))
            } else {
                None
            }
        };
        let l = image.layout;
        let fits = l.width == width && l.height == height && l.depth == depth;
        let Some((row, rows, pitch, slice)) = layout.filter(|_| fits) else {
            warn(Warn::ReaderImage, || {
                format!(
                    "the CPU reader's level 0 ({}x{}x{}) does not fit its item \
                     ({width}x{height}x{depth}, format {format}), or the item's layout is not the \
                     title's plain one: its table is left empty",
                    l.width, l.height, l.depth
                )
            });
            return finish_readback(t, item);
        };
        let image_row = l.row_pitch as u32;
        if image_row != row || l.rows != rows || pitch < u64::from(row) {
            (t.layer.note)(Note::LevelMeasures {
                reader: Reader::ReadbackOnce,
            });
            warn(Warn::ReaderImage, || {
                format!(
                    "the CPU reader's level 0 has rows of {image_row} bytes, {} a slice; its item \
                     reads {row}, {rows} at a pitch of {pitch}",
                    l.rows
                )
            });
        }
        let copy = u64::from(image_row.min(row));
        let length =
            slice * u64::from(depth - 1) + pitch * u64::from(rows.max(1) - 1) + u64::from(row);
        let mut plain = vec![0u8; length as usize];
        for z in 0..u64::from(depth) {
            for y in 0..u64::from(rows.min(l.rows)) {
                let from = ((z * u64::from(l.rows) + y) * u64::from(image_row)) as usize;
                let to = (slice * z + pitch * y) as usize;
                if let Some(bytes) = image.bytes.get(from..from + copy as usize) {
                    plain[to..to + copy as usize].copy_from_slice(bytes);
                }
            }
        }
        put::<u64>(item + 0x18, plain.as_ptr() as u64);
        put::<u8>(item + 0x4A, 1);
        // 0x1237C5
        put::<u8>(get::<usize>(tls_block(t, 0x12_37B2)? + 0x12A8) + 0x121A4, 1);
        // 0x1237E6
        let texel: extern "win64" fn(usize, usize, u64, u64, u64, u64, u64, u64, u64) -> u64 =
            std::mem::transmute(get::<usize>(get::<usize>(item)));
        let table = t.g(g.readback_table);
        let mut out = Block::<16>::new();
        let mut row_start = 0i32;
        for x in 0..width {
            for y in 0..height {
                texel(
                    item,
                    out.at_mut(),
                    u64::from(x),
                    u64::from(y),
                    0,
                    0,
                    0,
                    2,
                    0,
                );
                let index = row_start.wrapping_add(y as i32) as i64;
                put::<[u8; 16]>((table as i64 + 16 * index) as usize, out.0);
            }
            row_start = row_start.wrapping_add(height as i32);
        }
        drop(plain);
        finish_readback(t, item)?;
        tracing::debug!(
            "mips: the CPU reader's texture read ({width}x{height}) after {} calls with no level 0",
            t.state.no_image.load(Ordering::Relaxed)
        );
    }
    Ok(())
}

fn finish_readback(t: &At, item: usize) -> Done<()> {
    let g = &t.m.globals;
    // 0x123851
    tls_ready(t, 0x12_3851)?;
    // SAFETY: the title's item and globals.
    unsafe {
        t.call1(t.m.calls.item_free_dest, item as u64);
        t.call1(t.m.calls.item_free, item as u64);
        put::<u64>(t.g(g.readback_item), 0);
        put::<u8>(t.g(g.readback_done), 1);
    }
    Ok(())
}

pub(super) fn replaced(m: &Mips) -> [(&'static str, &Function, usize); 1] {
    [(
        "mips.readback_once",
        &m.readback_once,
        readback_once as *const () as usize,
    )]
}

#[cfg(test)]
#[path = "readback_tests.rs"]
mod tests;
