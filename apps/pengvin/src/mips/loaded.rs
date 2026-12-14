use super::*;

/// In place of `tex_init_loaded_q(texture, &map) -> texture` 0x325090.
pub(super) extern "win64" fn init_loaded(texture: u64, map: u64) -> u64 {
    stop(init_loaded_with(at(), texture as usize, map))
}

pub(super) fn row_dimensions(width: u16) -> (u32, u32) {
    let shift = 8 - (width & 7);
    (u32::from(width) >> shift, 1 << shift)
}

fn takes_no_object(t: &At, tex: usize, bind: u16) -> bool {
    // SAFETY: the title's texture.
    let (flags, desc_flags) = unsafe { (get::<u16>(tex + 0x10), get::<u8>(tex + 0x44)) };
    bind & 8 != 0 && !t.tracked(tex) && flags & 0x18 == 0 && desc_flags & 0x10 == 0
}

fn init_loaded_with(t: &At, tex: usize, map: u64) -> Done<u64> {
    let c = &t.m.calls;
    let texture = tex as u64;
    // SAFETY: the title's texture, being placed, and its map; the title's functions of these
    // arguments; the blocks live through each call.
    unsafe {
        // 0x32509B
        t.call2(c.place_base, texture, map);
        // 0x3250AB
        put::<usize>(tex, t.g(t.m.globals.loaded_vtable));
        let bind = get::<u16>(tex + 0xE);
        // 0x3250B4
        let state_track = t.call1(c.needs_state_track, u64::from(bind)) as u8 != 0;
        if state_track {
            // 0x3250D5
            let slices = if get::<u8>(tex + 0x3E) != 3 {
                u32::from(get::<u16>(tex + 0x3C))
            } else {
                1
            };
            // 0x3250D9
            t.call4(
                c.alloc_state_track,
                texture,
                u64::from(get::<u8>(tex + 0x42)),
                u64::from(slices),
                u64::from(bind),
            );
        }
        // 0x3250EB
        let size = (u32::from(get::<u16>(tex + 0xC)) & 0xFFF).wrapping_mul(get::<u32>(tex + 8));
        let plain = || t.call1(c.plain_size, (tex + 0x38) as u64) as u32;
        // 0x3250F6
        if size < plain() {
            let mut levels = get::<u8>(tex + 0x42).wrapping_sub(1);
            loop {
                put::<u8>(tex + 0x42, levels);
                if levels < 2 {
                    break;
                }
                let bytes = plain();
                levels = levels.wrapping_sub(1);
                if size >= bytes {
                    break;
                }
            }
        }
        // 0x325118
        let memory = get::<u64>(tex + 0x18);
        let handle = if memory == 0 || streamed::is_handle(memory) {
            warn(Warn::LoadedMemory, || {
                format!(
                    "loaded texture {tex:#x} placed with memory {memory:#x}: no handle is handed \
                     out for it"
                )
            });
            None
        } else if state_track || !takes_no_object(t, tex, bind) {
            (t.layer.note)(Note::TrackedLoadedOnStore);
            None
        } else {
            let mut desc = Block::<56>::new();
            t.d3d_desc(&mut desc, tex + 0x38, bind);
            let desc = desc.desc();
            t.note_format(&desc);
            if !(t.layer.can_hold)(&desc) {
                (t.layer.note)(Note::LoadedNoShapeOnStore);
                None
            } else {
                let (rows, words) = row_dimensions(get::<u16>(tex + 0x38));
                let bytes = std::slice::from_raw_parts(memory as *const u8, size as usize);
                let handle = (t.layer.hand_out_loaded)(&Loaded {
                    texture: tex,
                    desc,
                    bytes,
                    row_prefix: (rows * words * 4) as usize,
                });
                if handle == streamed::HANDLE {
                    (t.layer.note)(Note::TrackedLoadedOnStore);
                    None
                } else {
                    Some(handle)
                }
            }
        };
        let mut placement = Block::<48>::new();
        placement.u64(0x10, handle.unwrap_or(memory));
        placement.u64(0x18, u64::from(size));
        // 0x325141
        let created = t.call2(c.create_resource, texture, placement.at() as u64) as u8 != 0;
        if let Some(handle) = handle
            && get::<u64>(tex + 0x18) != handle
        {
            (t.layer.release)(handle);
        }
        if !created {
            return Err(Unreached {
                at: 0x32_522D,
                what: "tex_create_d3d_resource failed for a loaded texture",
                refused: None,
            });
        }
        // 0x325152
        t.call1(c.view_init, get::<u64>(tex + 0x28));
        let srv = get::<usize>(tex + 0x28);
        // 0x32515B
        let (array, flags13) = (get::<u16>(tex + 0x3C), get::<i8>(tex + 0x45));
        let single = |most: u16| array <= most && flags13 >= 0;
        let (dimension, kind) = match get::<u8>(tex + 0x3E) {
            // 0x3251EF
            0 => (0u8, if single(1) { 0x20u8 } else { 0x30 }),
            // 0x325244
            1 if get::<u8>(tex + 0x41) != 0 => (1, if single(1) { 0x50 } else { 0x70 }),
            // 0x325179
            1 => (1, if single(1) { 0x40 } else { 0x60 }),
            // 0x32520D
            2 => (2, if single(6) { 0x80 } else { 0x90 }),
            // 0x32523B
            3 => (3, 0xA0),
            // 0x325262
            _ => (4, 0x10),
        };
        // 0x325199
        put::<usize>(srv + 8, tex);
        put::<u8>(srv + 0x10, kind | dimension);
        put::<u32>(srv + 0x12, u32::MAX);
        put::<u16>(srv + 0x16, u16::MAX);
        // 0x3251B8
        let mut params = Block::<32>::new();
        params.copy16(4, t.g(t.m.globals.view_params_all));
        params.u64(0x14, 0);
        params.u32(0, u32::from(get::<u16>(tex + 0x4C)));
        let mut packed = Block::<16>::new();
        // 0x3251CB
        t.call3(
            c.view_params_clamp,
            texture,
            packed.at_mut() as u64,
            params.at_mut() as u64,
        );
        // 0x3251DA
        if views::write_view_with(t, srv, tex, params.at()) as u8 == 0 {
            return Err(Unreached {
                at: 0x32_5233,
                what: "desc_write_texture_srv failed for a loaded texture",
                refused: None,
            });
        }
    }
    Ok(texture)
}

/// In place of `tex_release(texture)` 0x4FB0460.
pub(super) extern "win64" fn release(texture: u64) -> u64 {
    stop(release_with(at(), texture as usize))
}

fn release_with(t: &At, tex: usize) -> Done<u64> {
    let c = &t.m.calls;
    // SAFETY: the title's texture, its attribute list and functions; the parts block lives
    // through the call.
    unsafe {
        let memory = get::<u64>(tex + 0x18);
        // 0x4FB0465
        if get::<u8>(tex + 0x44) & 0x40 != 0 && memory != 0 {
            return Err(Unreached {
                at: 0x4FB_0508,
                what: "tex_release of a texture with description flag 0x40 and memory",
                refused: None,
            });
        }
        // 0x4FB0479
        let mut parts = Block::<32>::new();
        parts.u64(0, get::<u64>(tex + 0x20));
        let mut flags = get::<u16>(tex + 0x10);
        let address = if flags & 4 != 0 {
            // 0x4FB04D2
            let address = views::gpu_address_with(t, tex);
            flags = get::<u16>(tex + 0x10);
            address
        } else {
            0
        };
        parts.u64(8, address);
        parts.u32(0x10, get::<u32>(tex + 0x14));
        parts.0[0x14] = (flags & 3) as u8;
        parts.0[0x15] = ((flags >> 6) & 1) as u8;
        if get::<u8>(tex + 0xE) & 0x40 != 0 {
            // 0x4FB04DD
            let private = flags & 4 != 0 || {
                // 0x4FB050E
                let mut node = get::<u64>(tex + 0x30);
                let mut private = true;
                while node != 0 {
                    let word = get::<u64>(node as usize);
                    if word & 7 == 2 {
                        private = get::<u8>(node as usize + 0x11) == 0xFF;
                        break;
                    }
                    node = word & !7;
                }
                private
            };
            // 0x4FB04E2
            if private && get::<u8>(tex + 0x45) & 4 != 0 {
                // 0x4FB04F0, 0x4FB0500
                let at = t.call2(c.cpu_address_of, memory, get::<u64>(tex + 0x20));
                let free: extern "win64" fn(u64, u64, u32) -> i32 =
                    std::mem::transmute(get::<usize>(t.g(t.m.globals.virtual_free)));
                free(at, 0, 0x8000);
            }
        }
        // 0x4FB04BC
        t.call1(c.release_parts, parts.at() as u64);
        put::<u64>(tex + 0x20, 0);
        if t.is_loaded(memory) {
            (t.layer.release)(memory);
            locked(&t.state.ramp).remove(&memory);
        }
    }
    Ok(0)
}

pub(super) fn loaded_handle(
    t: &At,
    texture: usize,
    reader: Reader,
    site: u64,
) -> Done<Option<u64>> {
    if texture == 0 {
        return Ok(None);
    }
    let address = views::texture_address(t, texture);
    if !streamed::is_handle(address) {
        return Ok(None);
    }
    if (t.layer.kind)(address) == Some(Kind::Loaded) {
        return Ok(Some(address));
    }
    t.note_not_loaded(address, reader);
    Err(Unreached {
        at: site,
        what: "a reader of loaded textures met a mip handle, or one naming nothing",
        refused: None,
    })
}

pub(super) fn block_format(format: u8) -> bool {
    format.wrapping_sub(70) < 15 || format.wrapping_sub(94) < 6 || format.wrapping_sub(121) < 4
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Measures {
    pub(super) row: u32,
    pub(super) slice: u32,
    pub(super) rows: u32,
    pub(super) depth: u32,
}

/// # Safety
/// `to` is writable for `len` bytes.
pub(super) unsafe fn lay_out(
    image: &Plain,
    m: Measures,
    to: *mut u8,
    len: usize,
    what: &str,
) -> bool {
    let (row_bytes, rows) = (image.layout.row_pitch as u32, image.layout.rows);
    let slice = row_bytes as usize * rows as usize;
    let slices = image.bytes.len().checked_div(slice).unwrap_or(0);
    let same = row_bytes == m.row && rows == m.rows && slices >= m.depth as usize;
    if !same {
        warn(Warn::LoadedImage, || {
            format!(
                "{what}: the level's image has rows of {row_bytes} bytes, {rows} a slice, {slices} \
                 slices; its layout {} bytes, {} rows, {} slices",
                m.row, m.rows, m.depth
            )
        });
    }
    let copy = row_bytes.min(m.row) as usize;
    for z in 0..(m.depth as usize).min(slices) {
        for y in 0..m.rows.min(rows) as usize {
            let from = z * slice + y * row_bytes as usize;
            let at = z * m.slice as usize + y * m.row as usize;
            if at + copy <= len
                && let Some(bytes) = image.bytes.get(from..from + copy)
            {
                // SAFETY: inside the caller's `len` bytes.
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.add(at), copy) };
            }
        }
    }
    same
}

// First 72 bytes match the title's XG layout object; `computer` (+8) stays null because our vtable never uses it.
#[repr(C)]
pub(super) struct PlainLayout {
    vtable: &'static LayoutVtable,
    computer: u64,
    tiled_row: u32,
    pub(super) level: u32,
    subresource: u32,
    slice_index: u32,
    pub(super) row: u32,
    slice: u32,
    pub(super) rows: u32,
    depth: u32,
    bytes_per_element: u32,
    pad: u32,
    pub(super) size: u64,
    slice_size: u64,
    element: u32,
}

const _: () = assert!(std::mem::offset_of!(PlainLayout, level) == 20);
const _: () = assert!(std::mem::offset_of!(PlainLayout, row) == 32);
const _: () = assert!(std::mem::offset_of!(PlainLayout, rows) == 40);
const _: () = assert!(std::mem::offset_of!(PlainLayout, bytes_per_element) == 48);
const _: () = assert!(std::mem::offset_of!(PlainLayout, slice_size) == 64);
const _: () = assert!(std::mem::offset_of!(PlainLayout, element) == 72);

impl PlainLayout {
    pub(super) fn measures(&self) -> Measures {
        Measures {
            row: self.row,
            slice: self.slice,
            rows: self.rows,
            depth: self.depth,
        }
    }
}

#[repr(C)]
pub(super) struct LayoutVtable {
    destroy: extern "win64" fn(*mut PlainLayout, u32) -> *mut PlainLayout,
    bytes_per_element: extern "win64" fn(*const PlainLayout) -> u32,
    texel_offset: extern "win64" fn(*const PlainLayout, u32, u32, u32, u32) -> u64,
    linear_offset: extern "win64" fn(*const PlainLayout, u32, u32, u32) -> u32,
    tile_copy: extern "win64" fn(*const PlainLayout, *mut u8, *const u8) -> u8,
    detile_copy: extern "win64" fn(*const PlainLayout, *mut u8, *const u8) -> u8,
    slice_size: extern "win64" fn(*const PlainLayout) -> u64,
    plain_size: extern "win64" fn(*const PlainLayout) -> u32,
}

static LAYOUT_VTABLE: LayoutVtable = LayoutVtable {
    destroy: layout_destroy,
    bytes_per_element: layout_bytes_per_element,
    texel_offset: layout_texel_offset,
    linear_offset: layout_linear_offset,
    tile_copy: layout_copy,
    detile_copy: layout_copy,
    slice_size: layout_slice_size,
    plain_size: layout_plain_size,
};

// Process-lifetime leaked objects; destruction is intentionally a no-op.
extern "win64" fn layout_destroy(layout: *mut PlainLayout, _delete: u32) -> *mut PlainLayout {
    layout
}

extern "win64" fn layout_bytes_per_element(layout: *const PlainLayout) -> u32 {
    // SAFETY: an object of this module's.
    unsafe { (*layout).bytes_per_element }
}

extern "win64" fn layout_texel_offset(
    layout: *const PlainLayout,
    x: u32,
    y: u32,
    z: u32,
    _sample: u32,
) -> u64 {
    // SAFETY: as above.
    let l = unsafe { &*layout };
    let z = if l.slice_index != 0 { l.slice_index } else { z };
    u64::from(x) * u64::from(l.element)
        + u64::from(y) * u64::from(l.row)
        + u64::from(z) * u64::from(l.slice)
}

extern "win64" fn layout_linear_offset(layout: *const PlainLayout, x: u32, y: u32, z: u32) -> u32 {
    // SAFETY: as above.
    let l = unsafe { &*layout };
    l.bytes_per_element
        .wrapping_mul(x)
        .wrapping_add(l.row.wrapping_mul(y))
        .wrapping_add(l.slice.wrapping_mul(z))
}

extern "win64" fn layout_copy(layout: *const PlainLayout, to: *mut u8, from: *const u8) -> u8 {
    // SAFETY: as above; the title's caller passes images of the plain size.
    unsafe {
        let bytes = (*layout).slice as usize * (*layout).depth as usize;
        if !std::ptr::eq(to, from) && bytes != 0 {
            std::ptr::copy_nonoverlapping(from, to, bytes);
        }
    }
    1
}

extern "win64" fn layout_slice_size(layout: *const PlainLayout) -> u64 {
    // SAFETY: as above.
    unsafe { (*layout).slice_size }
}

extern "win64" fn layout_plain_size(layout: *const PlainLayout) -> u32 {
    // SAFETY: as above.
    unsafe { (*layout).slice.wrapping_mul((*layout).depth) }
}

/// # Safety
/// `block` is readable for 24 bytes, the description the title's.
pub(super) unsafe fn plain_layout(t: &At, block: usize) -> usize {
    let c = &t.m.calls;
    // SAFETY: by the caller; the title's functions of these arguments.
    let layout = unsafe {
        let format = get::<u8>(block + 7);
        let level = get::<u32>(block + 16);
        let slice_index = get::<u32>(block + 20);
        let shift = if block_format(format) { 2 } else { 0 };
        let bits = t.call1(c.bits_per_element, u64::from(format)) as u32;
        let (format, level64) = (u64::from(format), u64::from(level));
        // 0x979D0C, 0x979D22, 0x979D34, 0x979D4B
        let row =
            (t.call3(c.row_pitch, u64::from(get::<u16>(block)), format, level64) as u32) << shift;
        let slice = t.call2(c.slice_pitch, block as u64, level64) as u32;
        let rows = (t.call3(
            c.level_extent,
            u64::from(get::<u16>(block + 2)),
            format,
            level64,
        ) as u32)
            >> shift;
        let depth = t.call3(
            c.level_depth,
            u64::from(get::<u16>(block + 4)),
            u64::from(get::<u8>(block + 6)),
            level64,
        ) as u32;
        PlainLayout {
            vtable: &LAYOUT_VTABLE,
            computer: 0,
            tiled_row: row,
            level,
            subresource: level
                .wrapping_add(slice_index.wrapping_mul(u32::from(get::<u8>(block + 0xA)))),
            slice_index: 0,
            row,
            slice,
            rows,
            depth,
            bytes_per_element: bits >> 3,
            pad: 0,
            size: u64::from(slice) * u64::from(depth),
            slice_size: u64::from(slice),
            element: if shift != 0 {
                (2 * bits) & 0x1FFF_FFFE
            } else {
                bits >> 3
            },
        }
    };
    Box::leak(Box::new(layout)) as *mut PlainLayout as usize
}

pub(super) fn replaced(m: &Mips) -> [(&'static str, &Function, usize); 2] {
    [
        (
            "mips.init_loaded",
            &m.init_loaded,
            init_loaded as *const () as usize,
        ),
        ("mips.release", &m.release, release as *const () as usize),
    ]
}

#[cfg(test)]
#[path = "loaded_tests.rs"]
mod tests;
