use super::loaded::{Measures, PlainLayout, block_format, lay_out, loaded_handle, plain_layout};
use super::*;

fn fill(t: &At, index: usize) -> Done<()> {
    use pengvin_game::hooks::{ViewLayout, ViewTexture};
    let f = &t.m.fills[index];
    let view = t.g(f.view);
    let function = f.function.rva as u64;
    // SAFETY: the title's view, globals, getters and texture.
    unsafe {
        if get::<u64>(view + 8) != 0 {
            return Ok(());
        }
        let (texture, swizzle_of) = match f.texture {
            ViewTexture::Global(at) => {
                let texture = get::<usize>(t.g(at));
                if texture == 0 {
                    return Ok(());
                }
                (texture, texture)
            }
            ViewTexture::Getter { call, thrice: true } => {
                if t.call0(call) == 0 {
                    return Ok(());
                }
                let texture = t.call0(call) as usize;
                let other = t.call0(call) as usize;
                if texture == 0 {
                    return Ok(());
                }
                (texture, other)
            }
            ViewTexture::Getter {
                call,
                thrice: false,
            } => {
                let texture = t.call0(call) as usize;
                if texture == 0 {
                    return Ok(());
                }
                (texture, texture)
            }
        };
        let swizzled = usize::from(get::<u8>(swizzle_of + 0x40) == 9);
        let (width, height) = (get::<u16>(texture + 0x38), get::<u16>(texture + 0x3A));
        let (entry, high) = match f.layout {
            ViewLayout::Fixed(entry) => (entry, height),
            ViewLayout::ByHeight {
                height: h,
                at,
                otherwise,
            } => {
                if height == h {
                    (at, h)
                } else {
                    (otherwise, height)
                }
            }
        };
        let title_layout =
            get::<usize>(t.g(t.m.globals.view_layouts) + 8 * (entry + 10 * swizzled));
        let size = u64::from(high) << 32 | u64::from(width);
        let (layout, texels) = match loaded_handle(t, texture, Reader::Fill, function)? {
            Some(handle) => loaded_view(t, texture, handle, title_layout, function)?,
            None => (
                title_layout,
                t.call2(
                    t.m.calls.cpu_address_of,
                    get(texture + 0x18),
                    get(texture + 0x20),
                ),
            ),
        };
        put::<usize>(view + 24, layout);
        put::<u64>(view + 16, size);
        put::<u64>(view + 8, texels);
    }
    Ok(())
}

/// # Safety
/// The title's texture and its layout object (or 0).
unsafe fn loaded_view(
    t: &At,
    texture: usize,
    handle: u64,
    title_layout: usize,
    function: u64,
) -> Done<(usize, u64)> {
    // SAFETY: by the caller.
    unsafe {
        let level = if title_layout != 0 {
            get::<u32>(title_layout + 20)
        } else {
            warn(Warn::ViewLayout, || {
                format!(
                    "the view filled at title+{function:#x} has no layout of the title's: level \
                     0 is read"
                )
            });
            0
        };
        let mut block = Block::<32>::new();
        block.0[..14].copy_from_slice(&get::<[u8; 14]>(texture + 0x38));
        block.0[14] = (get::<u16>(texture + 0x10) & 3) as u8;
        block.u32(16, level);
        block.u32(24, u32::from(get::<u16>(texture + 0xE)));
        let layout = plain_layout(t, block.at());
        let l = &*(layout as *const PlainLayout);
        let (title_row, title_rows) = if title_layout != 0 {
            (get::<u32>(title_layout + 32), get::<u32>(title_layout + 40))
        } else {
            (l.row, l.rows)
        };
        if (title_row, title_rows) != (l.row, l.rows) {
            let (row, rows) = (l.row, l.rows);
            (t.layer.note)(Note::LevelMeasures {
                reader: Reader::Fill,
            });
            warn(Warn::ViewLayout, || {
                format!(
                    "the view filled at title+{function:#x}: the title's layout is for rows of \
                     {title_row} bytes, {title_rows} rows; its texture's level {level} has {row}, \
                     {rows}"
                )
            });
        }
        let image =
            level_slices(t, texture, handle, level, 0, l.measures().depth).map_err(|refused| {
                Unreached {
                    at: function,
                    what: "a CPU sampler view's loaded texture has its level read back",
                    refused: Some(refused),
                }
            })?;
        let mut plain = vec![0u8; l.size as usize].into_boxed_slice();
        if !lay_out(
            &image,
            l.measures(),
            plain.as_mut_ptr(),
            plain.len(),
            "a CPU sampler view",
        ) {
            (t.layer.note)(Note::LevelMeasures {
                reader: Reader::Fill,
            });
        }
        let texels = plain.as_ptr() as u64;
        locked(&t.state.view_images).push(plain);
        Ok((layout, texels))
    }
}

/// Title ABI: array/cube readback items name one slice, whereas 3D items cover a whole volume (`depth`).
///
/// # Safety
/// `texture` is the title's texture of `handle`.
unsafe fn level_slices(
    t: &At,
    texture: usize,
    handle: u64,
    level: u32,
    first: u32,
    depth: u32,
) -> Result<Plain, Refused> {
    let read = |slice| {
        (t.layer.level)(handle, level, slice).map_err(|why| Refused {
            handle,
            level,
            slice,
            why: why.to_string(),
        })
    };
    // SAFETY: by the caller.
    let (array, dim) = unsafe { (get::<u16>(texture + 0x3C), get::<u8>(texture + 0x3E)) };
    if dim == 3 {
        return read(0);
    }
    let slices = u32::from(array).max(1);
    let count = depth.min(slices.saturating_sub(first)).max(1);
    let mut image = read(first)?;
    for slice in first + 1..first + count {
        let more = read(slice)?;
        image.bytes.extend_from_slice(&more.bytes);
    }
    image.layout.size = image.bytes.len() as u64;
    Ok(image)
}

const RAMP_FORMAT: u64 = 0x1C;

/// The ramp looks the texture up with no reference or lock held: the sampling thread keeps the image until its next sample.
pub(super) extern "win64" fn ramp_address(memory: u64, resource: u64) -> u64 {
    stop(ramp_address_with(at(), memory, resource))
}

fn ramp_address_with(t: &At, memory: u64, resource: u64) -> Done<u64> {
    let handle = if resource != 0 {
        // SAFETY: the title's resource object; its address method (vt+0x58).
        let address = unsafe { t.method0(resource as usize, 0x58) };
        if !streamed::is_handle(address) && t.is_loaded(memory) {
            memory
        } else {
            address
        }
    } else {
        memory
    };
    if !streamed::is_handle(handle) {
        warn(Warn::RampTexture, || {
            format!(
                "the colour ramp's texture (memory {memory:#x}, resource {resource:#x}) has no \
                 loaded handle: read at its memory through a plain layout"
            )
        });
        // SAFETY: `tex_cpu_address_of_q(memory, resource)`.
        return Ok(unsafe { t.call2(t.m.calls.cpu_address_of, memory, resource) });
    }
    if (t.layer.kind)(handle) != Some(Kind::Loaded) {
        t.note_not_loaded(handle, Reader::Ramp);
        return Err(Unreached {
            at: 0x77_A75D,
            what: "the colour ramp's texture is a mip handle, or one naming nothing",
            refused: None,
        });
    }
    if let Some(image) = locked(&t.state.ramp).get(&handle).cloned() {
        return Ok(held(image));
    }
    let image = match (t.layer.cached_level0)(handle) {
        Ok(image) => image,
        Err(why) => {
            warn(Warn::RampTexture, || {
                format!(
                    "the colour ramp's texture at handle {handle:#x} has no level 0 read back \
                     ({why}): not sampled"
                )
            });
            return Ok(0);
        }
    };
    // SAFETY: `tex_level_row_pitch_q(width, format, level)`.
    let row = unsafe {
        t.call3(
            t.m.calls.row_pitch,
            u64::from(image.layout.width),
            RAMP_FORMAT,
            0,
        ) as u32
    };
    let rows = image.layout.rows;
    let m = Measures {
        row,
        slice: row.wrapping_mul(rows),
        rows,
        depth: 1,
    };
    let mut plain = vec![0u8; m.slice as usize];
    // SAFETY: `plain`'s bytes.
    if !unsafe {
        lay_out(
            &image,
            m,
            plain.as_mut_ptr(),
            plain.len(),
            "the colour ramp",
        )
    } {
        (t.layer.note)(Note::LevelMeasures {
            reader: Reader::Ramp,
        });
    }
    let image = locked(&t.state.ramp)
        .entry(handle)
        .or_insert_with(|| Arc::from(plain))
        .clone();
    Ok(held(image))
}

thread_local! {
    static RAMP_HELD: std::cell::RefCell<Option<Arc<[u8]>>> = const { std::cell::RefCell::new(None) };
}

fn held(image: Arc<[u8]>) -> u64 {
    let at = image.as_ptr() as u64;
    RAMP_HELD.with(|h| *h.borrow_mut() = Some(image));
    at
}

pub(super) extern "win64" fn ramp_layout(block: u64) -> u64 {
    // SAFETY: the ramp's description block (0x77A7FE to 0x77A873).
    unsafe { plain_layout(at(), block as usize) as u64 }
}

const ROW_END: u32 = 0xFFFF_BBFF;

/// In place of `tex_rows_u32_read_from_memory_q(object)` 0x404D770.
pub(super) extern "win64" fn rows_from_memory(object: u64) -> u64 {
    stop(rows_from_memory_with(at(), object as usize));
    0
}

fn rows_from_memory_with(t: &At, o: usize) -> Done<()> {
    let c = &t.m.calls;
    // SAFETY: the title's object, drawable, texture list and textures, as its function reads
    // them; its allocator's memory.
    unsafe {
        // 0x404D78E
        let archetype = get::<u64>(o + 8);
        if archetype == 0 {
            return Ok(());
        }
        let drawable = t.call1(c.archetype_drawable, archetype) as usize;
        if drawable == 0 {
            return Ok(());
        }
        // 0x404D7B1
        let mut list = (get::<u64>(get::<usize>(drawable + 0x10) + 0x30) & !7) as usize;
        // 0x404D7BD
        let had = get::<u32>(o + 0x24) as usize;
        let rows_at = get::<usize>(o + 0x28);
        for e in (0..had).map(|i| rows_at + 16 * i) {
            put::<u32>(e + 4, 0);
            let values = get::<u64>(e + 8);
            if values != 0 {
                t.call1(c.free, values);
            }
            put::<u32>(e, 0);
            put::<u64>(e + 8, 0);
        }
        put::<u32>(o + 0x24, 0);
        if list == 0 {
            return Ok(());
        }
        // 0x404D81C
        let default = get::<u64>(t.g(t.m.globals.default_view));
        let (tex, rows, row_len) = loop {
            let tex = get::<usize>(list);
            if tex == 0 {
                return Ok(());
            }
            list += 8;
            if get::<u64>(tex + 0x28) != default && get::<u64>(tex + 0x18) != 0 {
                let (rows, words) = loaded::row_dimensions(get::<u16>(tex + 0x38));
                if rows != 0 {
                    break (tex, rows, words);
                }
            }
        };
        // 0x404D87B
        if get::<u32>(o + 0x20) < rows {
            // 0x404D89A
            let room = t.call2(c.alloc_aligned, 8, u64::from(rows << 4));
            if get::<u32>(o + 0x24) != 0 {
                return Err(Unreached {
                    at: 0x404_DA28,
                    what: "the object has rows after they were cleared",
                    refused: None,
                });
            }
            let old = get::<u64>(o + 0x28);
            if old != 0 {
                t.call1(c.free, old);
            }
            put::<u64>(o + 0x28, room);
            put::<u32>(o + 0x20, rows);
        }
        // 0x404D8ED
        let rows_at = get::<usize>(o + 0x28);
        if rows_at == 0 {
            return Err(Unreached {
                at: 0x404_D8FF,
                what: "no memory for the object's rows",
                refused: None,
            });
        }
        std::ptr::write_bytes(rows_at as *mut u8, 0, 16 * rows as usize);
        put::<u32>(o + 0x24, rows);
        let memory = get::<u64>(tex + 0x18);
        let placed = if streamed::is_handle(memory) {
            if (t.layer.kind)(memory) != Some(Kind::Loaded) {
                t.note_not_loaded(memory, Reader::RowsFromMemory);
                return Err(Unreached {
                    at: 0x404_D956,
                    what: "the rows' texture is a mip texture, whose memory is a handle",
                    refused: None,
                });
            }
            let len = 4 * rows as usize * row_len as usize;
            match (t.layer.row_prefix)(memory, len) {
                Some(bytes) => Some(bytes),
                None => {
                    return Err(Unreached {
                        at: 0x404_D956,
                        what: "the rows' loaded texture has no start of its memory kept",
                        refused: None,
                    });
                }
            }
        } else {
            None
        };
        let mut values = Vec::with_capacity(row_len as usize);
        for row in 0..rows {
            // 0x404D934
            let at = (u64::from((0x100u32 >> (get::<u8>(tex + 0x38) & 7)).wrapping_mul(row)) << 2)
                as usize;
            values.clear();
            for i in 0..row_len as usize {
                let value = match &placed {
                    Some(bytes) => match bytes.get(at + 4 * i..at + 4 * i + 4) {
                        Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                        None => {
                            return Err(Unreached {
                                at: 0x404_D956,
                                what: "a row read past the end of its loaded texture's memory",
                                refused: None,
                            });
                        }
                    },
                    None => get::<u32>(get::<usize>(tex + 0x18) + at + 4 * i),
                };
                if value == ROW_END {
                    break;
                }
                values.push(value);
            }
            // 0x404D975
            let count = values.len() as u32;
            let kept = if count == 0 {
                0
            } else {
                // 0x404D97D
                let kept = t.call2(c.alloc_aligned, 4, u64::from(count) << 2);
                if kept == 0 {
                    return Err(Unreached {
                        at: 0x404_DA0A,
                        what: "no memory for a row's values",
                        refused: None,
                    });
                }
                std::ptr::copy_nonoverlapping(values.as_ptr(), kept as *mut u32, count as usize);
                kept
            };
            // 0x404D9B4
            let e = get::<usize>(o + 0x28) + 16 * row as usize;
            put::<u32>(e + 4, 0);
            let old = get::<u64>(e + 8);
            if old != 0 {
                t.call1(c.free, old);
            }
            put::<u32>(e, count);
            put::<u32>(e + 4, count);
            put::<u64>(e + 8, kept);
        }
    }
    Ok(())
}

extern "win64" fn fill0() -> u64 {
    stop(fill(at(), 0));
    0
}
extern "win64" fn fill1() -> u64 {
    stop(fill(at(), 1));
    0
}
extern "win64" fn fill2() -> u64 {
    stop(fill(at(), 2));
    0
}
extern "win64" fn fill3() -> u64 {
    stop(fill(at(), 3));
    0
}
extern "win64" fn fill4() -> u64 {
    stop(fill(at(), 4));
    0
}
extern "win64" fn fill5() -> u64 {
    stop(fill(at(), 5));
    0
}
extern "win64" fn fill6() -> u64 {
    stop(fill(at(), 6));
    0
}
extern "win64" fn fill7() -> u64 {
    stop(fill(at(), 7));
    0
}

const FILLS: [(&str, extern "win64" fn() -> u64); 8] = [
    ("mips.fills[0]", fill0),
    ("mips.fills[1]", fill1),
    ("mips.fills[2]", fill2),
    ("mips.fills[3]", fill3),
    ("mips.fills[4]", fill4),
    ("mips.fills[5]", fill5),
    ("mips.fills[6]", fill6),
    ("mips.fills[7]", fill7),
];

fn readback_item(t: &At, texture: u64, level: u32, copy_out: bool) -> usize {
    // SAFETY: the title's function of these arguments.
    unsafe {
        t.call3(
            t.m.calls.readback_sync_level,
            texture,
            u64::from(level),
            u64::from(copy_out),
        ) as usize
    }
}

/// # Safety
/// `item` is a readback item the title made for `texture`, whose handle is `handle`.
unsafe fn give_image(
    t: &At,
    item: usize,
    texture: usize,
    handle: u64,
    reader: Reader,
    site: u64,
) -> Done<()> {
    let c = &t.m.calls;
    // SAFETY: by the caller; the title's layout object and functions.
    unsafe {
        if get::<u64>(item + 0x50) != 0 {
            warn(Warn::LoadedCopy, || {
                format!(
                    "readback item {item:#x} of loaded handle {handle:#x} has a GPU copy \
                     destination"
                )
            });
        }
        let layout = get::<usize>(item + 0x38);
        if layout == 0 || get::<usize>(layout) != t.g(t.m.globals.layout_vtable) {
            return Err(Unreached {
                at: site,
                what: "a loaded texture's readback item has no layout object of the title's",
                refused: None,
            });
        }
        // 0x56E1941
        let size = t.method0(layout, 56) as u32;
        put::<u32>(item + 0x24, size);
        // 0x56E195A
        let to = t.call1(c.new16, u64::from(size)) as usize;
        if to == 0 {
            return Err(Unreached {
                at: site,
                what: "xmem_new16 gave no memory for a readback item's image",
                refused: None,
            });
        }
        // 0x979D80
        let (level, slice) = (get::<u32>(item + 0x40), get::<u32>(item + 0x44));
        let depth = get::<u32>(layout + 44);
        let image =
            level_slices(t, texture, handle, level, slice, depth).map_err(|refused| Unreached {
                at: site,
                what: "a readback item's loaded texture has its level read back",
                refused: Some(refused),
            })?;
        let measures = Measures {
            row: get::<u32>(layout + 32),
            slice: get::<u32>(layout + 36),
            rows: get::<u32>(layout + 40),
            depth,
        };
        if !lay_out(
            &image,
            measures,
            to as *mut u8,
            size as usize,
            "a wind readback item",
        ) {
            (t.layer.note)(Note::LevelMeasures { reader });
        }
        // 0x979DB7
        t.call1(c.item_free_source, item as u64);
        put::<u64>(item + 0x18, to as u64);
        let mut bytes = get::<u32>(item + 0x24);
        if bytes == 0 {
            // 0x979DE0
            bytes = t.call1(c.plain_size, (item + 8) as u64) as u32;
        }
        put::<u32>(item + 0x24, bytes);
        // +0x4A marks plain (linear) data; +0x49 transfers ownership of the copied image to the item (0x56E1966).
        put::<u8>(item + 0x4A, 1);
        put::<u8>(item + 0x49, 1);
    }
    Ok(())
}

/// In place of `tex_bc_readback_sync_level0_q(texture) -> cache` 0x56E1990.
pub(super) extern "win64" fn bc_level0(texture: u64) -> u64 {
    stop(bc_level0_with(at(), texture as usize))
}

fn bc_level0_with(t: &At, tex: usize) -> Done<u64> {
    // SAFETY: the title's texture and its allocation of the cache.
    unsafe {
        // 0x56E199E
        let cache = t.call1(t.m.calls.new16, 0x4508) as usize;
        let handle = loaded_handle(t, tex, Reader::BcLevel0, 0x56E_19AE)?;
        // 0x56E19AE
        let item = readback_item(t, tex as u64, 0, handle.is_none());
        if let Some(handle) = handle
            && item != 0
        {
            give_image(t, item, tex, handle, Reader::BcLevel0, 0x56E_19AE)?;
        }
        put::<u64>(cache, item as u64);
        // 0x56E19B6
        if !block_format(get::<u8>(tex + 0x3F)) {
            return Err(Unreached {
                at: 0x56E_1A3C,
                what: "the wind's level 0 readback of a texture of no block format",
                refused: None,
            });
        }
        // 0x56E19DE
        std::ptr::write_bytes((cache + 0x4008) as *mut u8, 0xFF, 0x400);
        std::ptr::write_bytes((cache + 0x4408) as *mut u8, 0, 0x100);
        Ok(cache as u64)
    }
}

/// In place of `tex_wind_entry_level_readbacks_create_q(entry)` 0x9782F0.
pub(super) extern "win64" fn wind_levels(entry: u64) -> u64 {
    stop(wind_levels_with(at(), entry as usize))
}

fn wind_levels_with(t: &At, e: usize) -> Done<u64> {
    let c = &t.m.calls;
    // SAFETY: the title's entry, its array {+0xD8 capacity, +0xDC count, +0xE0 items} and texture.
    unsafe {
        let texture = get::<u64>(e + 0xD0);
        if texture == 0 || get::<u32>(e + 0xDC) != 0 {
            return Ok(texture);
        }
        // 0x97831C
        let mut levels = 1u32;
        if get::<u8>(e + 0xB9) == 1 {
            // 0x9783FB
            levels = u32::from(get::<u8>(texture as usize + 0x42));
            if levels == 0 {
                put::<u32>(e + 0xDC, 0);
                return Ok(texture);
            }
        }
        // 0x978331
        let count = if get::<u32>(e + 0xD8) >= levels {
            0
        } else {
            // 0x978342
            t.call2(c.array_reserve, (e + 0xD8) as u64, u64::from(levels));
            get::<u32>(e + 0xDC)
        };
        if count != levels {
            // 0x978371
            let items = get::<usize>(e + 0xE0);
            std::ptr::write_bytes(
                (items + 8 * count as usize) as *mut u8,
                0,
                8 * levels.wrapping_sub(count) as usize,
            );
        }
        put::<u32>(e + 0xDC, levels);
        let handle = loaded_handle(t, texture as usize, Reader::WindLevels, 0x97_83AA)?;
        for level in 0..levels {
            // 0x978391
            let cache = t.call1(c.new16, 0x1010) as usize;
            if cache != 0 {
                // 0x9783AA
                let item = readback_item(t, get::<u64>(e + 0xD0), level, false);
                if let Some(handle) = handle
                    && item != 0
                {
                    give_image(t, item, texture as usize, handle, Reader::WindLevels, 0x97_83AA)?;
                }
                // 0x9783B1
                for i in (0..0x1000).step_by(16) {
                    put::<u32>(cache + i, u32::MAX);
                    put::<u16>(cache + i + 12, 0);
                    put::<u64>(cache + i + 4, 0xDEAD_BEEF_DEAD_BEEF);
                }
                put::<u64>(cache + 0x1008, item as u64);
                put::<u32>(cache + 0x1000, 0x100);
            }
            // 0x9783E9
            put::<usize>(get::<usize>(e + 0xE0) + 8 * level as usize, cache);
        }
        Ok(get::<u64>(e + 0xE0))
    }
}

pub(super) fn replaced(m: &Mips) -> Vec<(&'static str, &Function, usize)> {
    let mut replaced = vec![
        (
            "mips.bc_level0",
            &m.bc_level0,
            bc_level0 as *const () as usize,
        ),
        (
            "mips.wind_levels",
            &m.wind_levels,
            wind_levels as *const () as usize,
        ),
        (
            "mips.rows_from_memory",
            &m.rows_from_memory,
            rows_from_memory as *const () as usize,
        ),
    ];
    for ((name, fill), f) in FILLS.iter().zip(&m.fills) {
        replaced.push((*name, &f.function, *fill as *const () as usize));
    }
    replaced
}

pub(super) fn calls(m: &Mips) -> [(&'static str, &CallSite, usize); 2] {
    [
        (
            "mips.ramp_address",
            &m.ramp_address,
            ramp_address as *const () as usize,
        ),
        (
            "mips.ramp_layout",
            &m.ramp_layout,
            ramp_layout as *const () as usize,
        ),
    ]
}

#[cfg(test)]
#[path = "readers_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "row_tests.rs"]
mod row_tests;
