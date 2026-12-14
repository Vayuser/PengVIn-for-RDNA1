use std::cell::RefCell;
use std::rc::Rc;

use super::super::fake::{self, Memory, Said};
use super::*;

const H: u64 = streamed::HANDLE | 0x31;

struct Tex {
    at: usize,
}

impl Tex {
    fn new(memory: &mut Memory, address: u64, dim: u8, array: u16, levels: u8) -> Self {
        let at = memory.alloc(0x80);
        // SAFETY: the tests' title memory.
        unsafe {
            put::<u16>(at + 0xE, 0x88);
            put::<u64>(at + 0x18, address);
            put::<u16>(at + 0x38, 256);
            put::<u16>(at + 0x3A, 128);
            put::<u16>(at + 0x3C, array);
            put::<u8>(at + 0x3E, dim);
            put::<u8>(at + 0x3F, 71);
            put::<u8>(at + 0x42, levels);
        }
        Self { at }
    }
    fn byte(&self, offset: usize, value: u8) {
        // SAFETY: as above.
        unsafe { put::<u8>(self.at + offset, value) }
    }
}

#[derive(Default)]
struct Seen {
    srv: Vec<u8>,
    resource: Vec<u8>,
    words: Vec<u8>,
}

fn bytes(at: u64, len: usize) -> Vec<u8> {
    // SAFETY: a block ours handed the stand-in, `len` bytes.
    unsafe { std::slice::from_raw_parts(at as *const u8, len).to_vec() }
}

fn dword(b: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(b[offset..offset + 4].try_into().expect("four bytes"))
}

fn qword(b: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(b[offset..offset + 8].try_into().expect("eight bytes"))
}

fn setup() -> (Memory, At, Rc<RefCell<Seen>>) {
    let mut memory = Memory::new();
    let m = fake::mips(&mut memory);
    let t = fake::at_over(m);
    // SAFETY: the tracked global.
    unsafe { put::<u16>(t.m.globals.tracked, 10) };
    let seen = Rc::new(RefCell::new(Seen::default()));
    let s = seen.clone();
    fake::answer("view_alloc", |a| {
        // SAFETY: the slot ours handed the stand-in.
        unsafe { put::<u64>(a[0] as usize, 0x5107) };
        0
    });
    fake::answer("view_desc", move |a| {
        s.borrow_mut().srv = bytes(a[1], 40);
        0
    });
    let s = seen.clone();
    fake::answer("create_placed_srv", move |a| {
        let mut s = s.borrow_mut();
        s.resource = bytes(a[0], 56);
        s.words = bytes(a[1], 64);
        1
    });
    let s = seen.clone();
    fake::answer("create_srv", move |a| {
        s.borrow_mut().srv = bytes(a[1], 40);
        1
    });
    fake::answer("d3d_desc", |a| {
        // SAFETY: the 56-byte block ours handed the stand-in: width, height, levels.
        unsafe {
            put::<u64>(a[0] as usize + 0x10, 256);
            put::<u32>(a[0] as usize + 0x18, 128);
            put::<u16>(a[0] as usize + 0x1E, 9);
        }
        0
    });
    (memory, t, seen)
}

fn params(memory: &mut Memory, kind: u8, plane: u8) -> usize {
    let p = memory.alloc(0x20);
    // SAFETY: the tests' title memory.
    unsafe {
        put::<u32>(p, 2);
        put::<u32>(p + 4, 1);
        put::<u32>(p + 8, 8);
        put::<u32>(p + 0xC, 2);
        put::<u32>(p + 0x10, 3);
        put::<u32>(p + 0x14, 1);
        put::<u8>(p + 0x18, plane);
        put::<u8>(p + 0x19, kind);
    }
    p
}

#[test]
fn the_gpu_address_of_a_texture_is_its_resource_objects_or_its_memory() {
    let (mut memory, t, _) = setup();
    let plain = Tex::new(&mut memory, 0x1_2000, 1, 1, 1);
    assert_eq!(gpu_address_with(&t, plain.at), 0x1_2000);
    let resource = fake::object(&mut memory, 0x58, fake::resource_address_fn());
    fake::answer("resource_address", |_| 0x9_0000);
    let backed = Tex::new(&mut memory, 0, 1, 1, 1);
    // SAFETY: the texture's resource field.
    unsafe { put::<usize>(backed.at + 0x20, resource) };
    assert_eq!(gpu_address_with(&t, backed.at), 0x9_0000);
    assert_eq!(fake::calls_of("resource_address"), [vec![resource as u64]]);
    assert!(fake::said().is_empty());
}

#[test]
fn the_gpu_address_of_a_mip_handle_is_counted_and_a_loaded_one_is_not() {
    let (mut memory, t, _) = setup();
    fake::layer(|l| {
        l.kinds.insert(H, Kind::Whole);
        l.kinds.insert(H + 1, Kind::Loaded);
    });
    let mip = Tex::new(&mut memory, H, 1, 1, 1);
    let loaded = Tex::new(&mut memory, H + 1, 1, 1, 1);
    assert_eq!(gpu_address_with(&t, mip.at), H, "given as it is");
    assert_eq!(gpu_address_with(&t, loaded.at), H + 1);
    let said = fake::said();
    assert!(
        matches!(
            said[..],
            [Said::Note(Note::MipAtReader(streamed::Reader::GpuAddress))]
        ),
        "{said:?}"
    );
    let dead = Tex::new(&mut memory, H + 2, 1, 1, 1);
    fake::reset();
    assert_eq!(gpu_address_with(&t, dead.at), H + 2);
    let said = fake::said();
    assert!(
        matches!(
            said[..],
            [Said::Note(Note::StaleAtReader(streamed::Reader::GpuAddress))]
        ),
        "a handle naming nothing live: {said:?}"
    );
}

#[test]
fn a_2d_view_of_a_handle_goes_to_the_titles_placed_view_with_the_handle_in_its_words() {
    let (mut memory, t, seen) = setup();
    let tex = Tex::new(&mut memory, H, 1, 1, 9);
    let view = memory.alloc(0x20);
    let p = params(&mut memory, 0, 0);
    assert_eq!(write_view_with(&t, view, tex.at, p), 1);
    // SAFETY: the view's slot field.
    assert_eq!(
        unsafe { get::<u64>(view + 0x18) },
        0x5107,
        "the slot the pool gave"
    );
    let s = seen.borrow();
    assert_eq!(dword(&s.srv, 0), 71, "the texture's format");
    assert_eq!(dword(&s.srv, 4), 4, "a 2D view");
    assert_eq!(dword(&s.srv, 8), 0x1688, "mapping 2");
    assert_eq!(
        qword(&s.srv, 0x10),
        8 << 32 | 1,
        "the parameters' first level and count"
    );
    assert_eq!(dword(&s.srv, 0x1C), 1f32.to_bits());
    assert_eq!(
        qword(&s.words, 0x28),
        H,
        "words 10/11: the handle, decoded by the device"
    );
    assert_eq!(dword(&s.words, 0x3C), 3);
    assert_eq!(
        qword(&s.resource, 0x10),
        256,
        "the texture's full description"
    );
    let placed = fake::calls_of("create_placed_srv");
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0][2], 0x5107);
    assert_eq!(
        fake::calls_of("d3d_desc")[0][1..],
        [tex.at as u64 + 0x38, 0x88, 1]
    );
    assert!(
        fake::calls_of("publish_record").is_empty(),
        "the placed call publishes it"
    );
    assert!(fake::said().is_empty(), "no layer call");
}

#[test]
fn a_cube_and_a_cube_array_view_take_their_kinds() {
    let (mut memory, t, seen) = setup();
    let p = params(&mut memory, 0, 0);
    let view = memory.alloc(0x20);
    let cube = Tex::new(&mut memory, H, 2, 6, 9);
    write_view_with(&t, view, cube.at, p);
    assert_eq!(dword(&seen.borrow().srv, 4), 9);
    let cubes = Tex::new(&mut memory, H, 2, 12, 9);
    write_view_with(&t, view, cubes.at, p);
    let s = seen.borrow();
    assert_eq!(dword(&s.srv, 4), 10);
    assert_eq!(
        dword(&s.srv, 0x18),
        2 * 6,
        "the parameters' first cube, in faces"
    );
    assert_eq!(dword(&s.srv, 0x1C), 3);
}

#[test]
fn a_view_of_a_plane_the_format_has_not_is_refused() {
    let (mut memory, t, _) = setup();
    let tex = Tex::new(&mut memory, H, 1, 1, 9);
    tex.byte(0x3F, 0x37);
    let view = memory.alloc(0x20);
    assert_eq!(
        write_view_with(&t, view, tex.at, params(&mut memory, 0, 0)),
        0
    );
    assert_eq!(
        write_view_with(&t, view, tex.at, params(&mut memory, 1, 1)),
        0,
        "kind 1"
    );
    assert!(fake::calls_of("create_placed_srv").is_empty());
    assert_eq!(
        write_view_with(&t, view, tex.at, params(&mut memory, 0, 1)),
        1,
        "its plane 1"
    );
}

#[test]
fn a_tracked_textures_view_is_its_resource_objects() {
    let (mut memory, t, seen) = setup();
    let tex = Tex::new(&mut memory, 0x4_0000, 1, 1, 9);
    // SAFETY: the texture's tracking word and resource field.
    unsafe {
        put::<u16>(tex.at + 0x12, 3);
        put::<u64>(tex.at + 0x20, 0xAB00);
    }
    let view = memory.alloc(0x20);
    assert_eq!(
        write_view_with(&t, view, tex.at, params(&mut memory, 0, 0)),
        1
    );
    assert_eq!(fake::calls_of("create_srv")[0][0], 0xAB00);
    assert_eq!(fake::calls_of("create_srv")[0][2], 0x5107);
    assert_eq!(dword(&seen.borrow().srv, 4), 4);
    assert!(fake::calls_of("create_placed_srv").is_empty());
}

#[test]
fn an_alias_view_takes_the_resource_objects_description() {
    let (mut memory, t, seen) = setup();
    let resource = fake::object(&mut memory, 0x50, fake::resource_describe_fn());
    fake::answer("resource_describe", |a| {
        // SAFETY: the 56-byte block ours handed the stand-in.
        unsafe { put::<u8>(a[1] as usize + 0x30, 0xFF) };
        0
    });
    let tex = Tex::new(&mut memory, 0x4_0000, 1, 1, 9);
    tex.byte(0x4B, 0x1D);
    // SAFETY: the texture's resource field.
    unsafe { put::<usize>(tex.at + 0x20, resource) };
    let p = params(&mut memory, 0, 0);
    // SAFETY: the parameters' alias flag.
    unsafe { put::<u8>(p + 0x1B, 1) };
    fake::answer("resource_address", |_| 0x4_0000);
    let resource_address = fake::resource_address_fn();
    // SAFETY: the stand-in's vtable, its GPU address method too.
    unsafe { put::<usize>(get::<usize>(resource) + 0x58, resource_address) };
    let view = memory.alloc(0x20);
    assert_eq!(write_view_with(&t, view, tex.at, p), 1);
    let s = seen.borrow();
    assert_eq!(dword(&s.srv, 0), 0x1D, "the alias format");
    assert_eq!(dword(&s.resource, 0x20), 0x1D);
    assert_eq!(
        s.resource[0x30], 0xFA,
        "render-target and unordered-access flags off"
    );
    assert!(fake::calls_of("d3d_desc").is_empty());
}

#[test]
fn a_cube_of_a_handle_is_rewritten_from_its_first_level_of_the_full_description() {
    let (mut memory, t, seen) = setup();
    let tex = Tex::new(&mut memory, H, 2, 6, 9);
    let view = memory.alloc(0x20);
    // SAFETY: the view's texture and slot.
    unsafe {
        put::<usize>(view + 8, tex.at);
        put::<u64>(view + 0x18, 0x5108);
    }
    assert_eq!(rewrite_view_with(&t, view, 3, 2), 1);
    let s = seen.borrow();
    assert_eq!(dword(&s.srv, 4), 9, "a cube");
    assert_eq!(
        (dword(&s.srv, 0x10), dword(&s.srv, 0x14)),
        (3, 6),
        "from level 3, six levels"
    );
    assert_eq!(qword(&s.resource, 0x10), 256, "not shifted");
    assert_eq!(s.resource[0x1E], 9);
    assert_eq!(qword(&s.words, 0x28), H);
    assert_eq!(fake::calls_of("create_placed_srv")[0][2], 0x5108);
}

#[test]
fn a_cube_at_an_address_is_rewritten_from_level_0_of_the_shifted_description() {
    let (mut memory, t, seen) = setup();
    let tex = Tex::new(&mut memory, 0x7_0000, 2, 6, 9);
    let view = memory.alloc(0x20);
    // SAFETY: the view's texture.
    unsafe { put::<usize>(view + 8, tex.at) };
    rewrite_view_with(&t, view, 3, 2);
    let s = seen.borrow();
    assert_eq!((dword(&s.srv, 0x10), dword(&s.srv, 0x14)), (0, 6));
    assert_eq!(qword(&s.resource, 0x10), 256 >> 3);
    assert_eq!(dword(&s.resource, 0x18), 128 >> 3);
    assert_eq!(s.resource[0x1E], 9 - 3, "the levels from 3");
}

#[test]
fn a_rewrite_to_15_shows_the_coarsest_level_and_arrays_keep_their_slices() {
    let (mut memory, t, seen) = setup();
    let tex = Tex::new(&mut memory, H, 1, 4, 9);
    let view = memory.alloc(0x20);
    // SAFETY: the view's texture.
    unsafe { put::<usize>(view + 8, tex.at) };
    rewrite_view_with(&t, view, 15, 0);
    {
        let s = seen.borrow();
        assert_eq!(dword(&s.srv, 4), 5, "a 2D array");
        assert_eq!(
            (dword(&s.srv, 0x10), dword(&s.srv, 0x14)),
            (8, 1),
            "the last level alone"
        );
        assert_eq!(dword(&s.srv, 0x1C), 4, "every slice");
        assert_eq!(dword(&s.srv, 8), 0x1924, "mapping 0");
    }
    let volume = Tex::new(&mut memory, H, 3, 2, 9);
    // SAFETY: as above.
    unsafe { put::<usize>(view + 8, volume.at) };
    rewrite_view_with(&t, view, 1, 2);
    let s = seen.borrow();
    assert_eq!(dword(&s.srv, 4), 8, "a volume");
    assert_eq!(
        (dword(&s.srv, 0x10), dword(&s.srv, 0x14), dword(&s.srv, 0x18)),
        (1, 8, 0),
        "from level 1, eight levels, clamp 0"
    );
}

#[test]
fn a_plain_2d_texture_is_rewritten_from_its_first_level_with_the_levels_left() {
    for (address, tracked) in [(H, false), (0x7_0000, false), (0x7_0000, true)] {
        let (mut memory, t, seen) = setup();
        let tex = Tex::new(&mut memory, address, 1, 1, 9);
        let view = memory.alloc(0x20);
        // SAFETY: the view's texture and slot; the texture's tracking word and resource.
        unsafe {
            put::<usize>(view + 8, tex.at);
            put::<u64>(view + 0x18, 0x5109);
            if tracked {
                put::<u16>(tex.at + 0x12, 3);
                put::<u64>(tex.at + 0x20, 0xAB00);
            }
        }
        assert_eq!(rewrite_view_with(&t, view, 3, 0), 1);
        let s = seen.borrow();
        let what = format!("{address:#x}, tracked {tracked}");
        assert_eq!(dword(&s.srv, 0), 71, "{what}: the texture's format");
        assert_eq!(dword(&s.srv, 4), 4, "{what}: a 2D view");
        assert_eq!(dword(&s.srv, 8), 0x1924, "{what}: mapping 0");
        assert_eq!(
            (dword(&s.srv, 0x10), dword(&s.srv, 0x14)),
            (3, 6),
            "{what}: from level 3, the six levels left"
        );
        assert_eq!(
            (dword(&s.srv, 0x18), dword(&s.srv, 0x1C)),
            (0, 0),
            "{what}: format 71 is not 0x16"
        );
        if tracked {
            assert_eq!(fake::calls_of("create_srv")[0][0], 0xAB00, "{what}");
            assert!(fake::calls_of("create_placed_srv").is_empty(), "{what}");
        } else {
            assert_eq!(qword(&s.resource, 0x10), 256, "{what}: not shifted");
            assert_eq!(qword(&s.words, 0x28), address, "{what}: at its memory");
            assert_eq!(fake::calls_of("create_placed_srv")[0][2], 0x5109, "{what}");
        }
        drop(s);
        fake::clear();
    }
    let (mut memory, t, seen) = setup();
    let tex = Tex::new(&mut memory, H, 1, 1, 9);
    tex.byte(0x3F, 0x16);
    let view = memory.alloc(0x20);
    // SAFETY: the view's texture.
    unsafe { put::<usize>(view + 8, tex.at) };
    rewrite_view_with(&t, view, 0, 2);
    let s = seen.borrow();
    assert_eq!(
        (dword(&s.srv, 0x10), dword(&s.srv, 0x14), dword(&s.srv, 0x18)),
        (0, 9, 1)
    );
}
