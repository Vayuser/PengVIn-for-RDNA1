use std::cell::RefCell;
use std::rc::Rc;

use super::super::fake::{self, Memory, Said};
use super::*;

const H: u64 = streamed::HANDLE | 0x51;

struct Placing {
    tex: usize,
    srv: usize,
    bytes: Vec<u8>,
}

fn placing(memory: &mut Memory, size: u32, dim: u8) -> Placing {
    let tex = memory.alloc(0x80);
    let srv = memory.alloc(0x20);
    let bytes: Vec<u8> = (0..size).map(|i| i as u8).collect();
    let at = memory.alloc(size as usize);
    // SAFETY: the tests' title memory.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        put::<u32>(tex + 8, size);
        put::<u16>(tex + 0xC, 0x7001);
        put::<u16>(tex + 0xE, 0x88);
        put::<u64>(tex + 0x18, at as u64);
        put::<usize>(tex + 0x28, srv);
        put::<u16>(tex + 0x38, 13);
        put::<u16>(tex + 0x3A, 1);
        put::<u16>(tex + 0x3C, 1);
        put::<u8>(tex + 0x3E, dim);
        put::<u8>(tex + 0x3F, 28);
        put::<u8>(tex + 0x42, 5);
        put::<u16>(tex + 0x4C, 0x2A);
    }
    Placing { tex, srv, bytes }
}

type Placed = Rc<RefCell<Vec<(u64, u64)>>>;

fn setup() -> (Memory, At, Placed) {
    let mut memory = Memory::new();
    let m = fake::mips(&mut memory);
    let t = fake::at_over(m);
    // SAFETY: the tracked global.
    unsafe { put::<u16>(t.m.globals.tracked, 10) };
    fake::answer("plain_size", |_| 0);
    fake::answer("d3d_desc", |a| {
        // SAFETY: the 56-byte block ours handed the stand-in.
        unsafe { put::<u32>(a[0] as usize + 32, 28) };
        0
    });
    let placed = Rc::new(RefCell::new(Vec::new()));
    let seen = placed.clone();
    fake::answer("create_resource", move |a| {
        // SAFETY: the texture and the placement block ours handed the stand-in.
        unsafe {
            let (address, size) = (
                get::<u64>(a[1] as usize + 0x10),
                get::<u64>(a[1] as usize + 0x18),
            );
            seen.borrow_mut().push((address, size));
            put::<u64>(a[0] as usize + 0x18, address);
        }
        1
    });
    (memory, t, placed)
}

#[test]
fn a_loaded_texture_is_handed_out_with_its_bytes_and_placed_at_the_handle() {
    let (mut memory, t, placed) = setup();
    let p = placing(&mut memory, 0x40, 1);
    // SAFETY: the title's 16 bytes of every level and slice.
    unsafe { put::<[u8; 16]>(t.m.globals.view_params_all, [9; 16]) };
    let params = Rc::new(RefCell::new((0, 0)));
    let seen = params.clone();
    fake::answer("view_params_clamp", move |a| {
        // SAFETY: the parameters block ours handed the stand-in.
        *seen.borrow_mut() = unsafe { (get::<u32>(a[2] as usize), get::<u32>(a[2] as usize + 4)) };
        0
    });
    assert_eq!(init_loaded_with(&t, p.tex, 0x3333), Ok(p.tex as u64));
    let said = fake::said();
    let Said::HandOutLoaded {
        texture,
        desc,
        bytes,
        row_prefix,
    } = &said[0]
    else {
        panic!("a loaded hand-out first: {said:?}");
    };
    assert_eq!(*texture, p.tex);
    assert_eq!(desc[8], 28, "the title's description of the texture");
    assert_eq!(*bytes, p.bytes, "count * stride bytes at its memory");
    assert_eq!(*row_prefix, 32, "one row of eight words");
    let handle = streamed::HANDLE | 1;
    assert_eq!(placed.borrow()[..], [(handle, 0x40)]);
    assert_eq!(said.len(), 1, "named by the memory field: kept");
    assert_eq!(fake::calls_of("place_base"), [vec![p.tex as u64, 0x3333]]);
    // SAFETY: the texture and its view object.
    unsafe {
        assert_eq!(get::<usize>(p.tex), t.m.globals.loaded_vtable);
        assert_eq!(get::<u64>(p.tex + 0x18), handle);
        assert_eq!(get::<usize>(p.srv + 8), p.tex);
        assert_eq!(get::<u8>(p.srv + 0x10), 0x41, "a 2D view of one slice");
        assert_eq!(get::<u32>(p.srv + 0x12), u32::MAX);
    }
    assert_eq!(fake::calls_of("view_params_clamp")[0][0], p.tex as u64);
    assert_eq!(
        *params.borrow(),
        (0x2A, 0x0909_0909),
        "word +0x4C, every level and slice"
    );
    assert_eq!(fake::calls_of("view_alloc").len(), 1, "the view written");
    assert!(fake::calls_of("alloc_state_track").is_empty());
}

#[test]
fn the_level_count_is_cut_while_the_bytes_are_under_the_descriptions() {
    let (mut memory, t, _) = setup();
    let p = placing(&mut memory, 0x400, 1);
    let levels_at = p.tex + 0x42;
    // SAFETY: the texture's levels byte.
    fake::answer("plain_size", move |_| {
        0x100 << unsafe { get::<u8>(levels_at) }
    });
    init_loaded_with(&t, p.tex, 0).expect("transcribed");
    // SAFETY: as above.
    assert_eq!(
        unsafe { get::<u8>(levels_at) },
        2,
        "0x100 << 2 bytes fit 0x400"
    );
}

#[test]
fn a_tracked_loaded_texture_stays_at_its_memory_and_is_counted() {
    let (mut memory, t, placed) = setup();
    let p = placing(&mut memory, 0x40, 3);
    fake::answer("needs_state_track", |_| 1);
    init_loaded_with(&t, p.tex, 0).expect("transcribed");
    assert_eq!(
        fake::calls_of("alloc_state_track"),
        [vec![p.tex as u64, 5, 1, 0x88]],
        "a volume: one slice"
    );
    let said = fake::said();
    assert!(
        matches!(said[..], [Said::Note(Note::TrackedLoadedOnStore)]),
        "{said:?}"
    );
    // SAFETY: the texture's memory field, at its place.
    let memory_at = unsafe { get::<u64>(p.tex + 0x18) };
    assert!(!streamed::is_handle(memory_at));
    assert_eq!(
        placed.borrow()[0].0,
        memory_at,
        "placed at its title memory"
    );
    fake::clear();
    let (mut memory, t, _) = setup();
    let p = placing(&mut memory, 0x40, 1);
    // SAFETY: its tracking word.
    unsafe { put::<u16>(p.tex + 0x12, 2) };
    init_loaded_with(&t, p.tex, 0).expect("transcribed");
    assert!(
        matches!(fake::said()[..], [Said::Note(Note::TrackedLoadedOnStore)]),
        "tracked by its word"
    );
}

#[test]
fn a_loaded_texture_the_title_would_make_an_object_for_stays_at_its_memory_and_is_counted() {
    let cases: [(&str, usize, u16); 4] = [
        ("bind without bit 3", 0xE, 0x80),
        ("flags +0x10 bit 3", 0x10, 0x08),
        ("flags +0x10 bit 4", 0x10, 0x10),
        ("description flag +0x44 bit 4", 0x44, 0x10),
    ];
    for (what, offset, value) in cases {
        let (mut memory, t, placed) = setup();
        let p = placing(&mut memory, 0x40, 1);
        // SAFETY: the texture's field.
        let memory_at = unsafe {
            if offset == 0x44 {
                put::<u8>(p.tex + offset, value as u8);
            } else {
                put::<u16>(p.tex + offset, value);
            }
            get::<u64>(p.tex + 0x18)
        };
        init_loaded_with(&t, p.tex, 0).expect("transcribed");
        let said = fake::said();
        assert!(
            matches!(said[..], [Said::Note(Note::TrackedLoadedOnStore)]),
            "{what}: {said:?}"
        );
        assert_eq!(placed.borrow()[0].0, memory_at, "{what}: at its memory");
        fake::clear();
    }
}

#[test]
fn a_loaded_texture_with_no_memory_or_a_handle_already_is_not_handed_out() {
    for memory_at in [0, H] {
        let (mut memory, t, placed) = setup();
        let p = placing(&mut memory, 0x40, 1);
        // SAFETY: the texture's memory field.
        unsafe { put::<u64>(p.tex + 0x18, memory_at) };
        init_loaded_with(&t, p.tex, 0).expect("transcribed");
        assert!(fake::said().is_empty(), "{memory_at:#x}");
        assert_eq!(placed.borrow()[0].0, memory_at);
        fake::reset();
    }
}

#[test]
fn a_handle_the_memory_field_does_not_name_after_the_resource_is_made_is_released() {
    let (mut memory, t, _) = setup();
    let p = placing(&mut memory, 0x40, 1);
    fake::answer("create_resource", |a| {
        // SAFETY: the texture ours handed the stand-in.
        unsafe { put::<u64>(a[0] as usize + 0x18, 0) };
        1
    });
    init_loaded_with(&t, p.tex, 0).expect("transcribed");
    let said = fake::said();
    assert!(
        matches!(said[1], Said::Release(h) if h == streamed::HANDLE | 1),
        "{said:?}"
    );
}

#[test]
fn a_handle_released_is_the_one_handed_out_when_the_memory_field_names_another_value() {
    for left in [0x7_0000, H] {
        let (mut memory, t, _) = setup();
        let p = placing(&mut memory, 0x40, 1);
        fake::answer("create_resource", move |a| {
            // SAFETY: the texture ours handed the stand-in.
            unsafe { put::<u64>(a[0] as usize + 0x18, left) };
            1
        });
        init_loaded_with(&t, p.tex, 0).expect("transcribed");
        let releases: Vec<u64> = fake::said()
            .into_iter()
            .filter_map(|s| match s {
                Said::Release(h) => Some(h),
                _ => None,
            })
            .collect();
        assert_eq!(releases, [streamed::HANDLE | 1], "field left {left:#x}");
        // SAFETY: the texture's memory field.
        assert_eq!(unsafe { get::<u64>(p.tex + 0x18) }, left, "as the title left it");
        fake::clear();
    }
}

#[test]
fn a_resource_the_title_could_not_make_is_a_branch_not_transcribed() {
    let (mut memory, t, _) = setup();
    let p = placing(&mut memory, 0x40, 1);
    fake::answer("create_resource", |_| 0);
    assert_eq!(
        init_loaded_with(&t, p.tex, 0).map_err(|u| u.at),
        Err(0x32_522D)
    );
    assert!(
        matches!(
            fake::said()[..],
            [Said::HandOutLoaded { .. }, Said::Release(_)]
        ),
        "the handle nothing names is released first"
    );
}

#[test]
fn a_layer_out_of_indices_leaves_the_texture_at_its_memory_counted() {
    let (mut memory, t, placed) = setup();
    let p = placing(&mut memory, 0x40, 1);
    // SAFETY: the texture's memory field.
    let memory_at = unsafe { get::<u64>(p.tex + 0x18) };
    fake::layer(|l| l.next = Some(streamed::HANDLE));
    init_loaded_with(&t, p.tex, 0).expect("transcribed");
    assert_eq!(placed.borrow()[0].0, memory_at, "placed at its title memory");
    let said = fake::said();
    assert!(
        matches!(
            said[..],
            [
                Said::HandOutLoaded { .. },
                Said::Note(Note::TrackedLoadedOnStore)
            ]
        ),
        "counted, nothing to release: {said:?}"
    );
}

fn describe(at: usize, dimension: u32, (width, height): (u64, u32), format: u32, samples: u32) {
    // SAFETY: the 56-byte block ours handed the stand-in.
    unsafe {
        put::<u32>(at, dimension);
        put::<u64>(at + 16, width);
        put::<u32>(at + 24, height);
        put::<u32>(at + 28, 0x1_0001);
        put::<u32>(at + 32, format);
        put::<u32>(at + 36, samples);
    }
}

#[test]
fn a_loaded_texture_the_layer_cannot_hold_gets_no_handle_and_stays_at_its_memory_counted() {
    for (what, dimension, side, format, samples) in [
        ("format 121", 3, (64, 64), 121, 1),
        ("two samples", 3, (64, 64), 28, 2),
    ] {
        fake::clear();
        let (mut memory, mut t, placed) = setup();
        t.layer.can_hold = streamed::can_hold;
        fake::answer("d3d_desc", move |a| {
            describe(a[0] as usize, dimension, side, format, samples);
            0
        });
        let p = placing(&mut memory, 0x40, 1);
        // SAFETY: the texture's memory field.
        let memory_at = unsafe { get::<u64>(p.tex + 0x18) };
        assert_eq!(init_loaded_with(&t, p.tex, 0), Ok(p.tex as u64), "{what}");
        let said = fake::said();
        let rest = match &said[..] {
            [Said::Note(Note::Format121To124 { dxgi: 121 }), rest @ ..] if format == 121 => rest,
            all => all,
        };
        assert!(
            matches!(rest, [Said::Note(Note::LoadedNoShapeOnStore)]),
            "{what}: no hand-out, counted: {said:?}"
        );
        assert_eq!(
            placed.borrow()[..],
            [(memory_at, 0x40)],
            "{what}: placed at its title memory"
        );
        // SAFETY: the texture and its view object.
        unsafe {
            assert_eq!(get::<u64>(p.tex + 0x18), memory_at, "{what}");
            assert_eq!(get::<usize>(p.srv + 8), p.tex, "{what}: its view written as any");
        }
        assert_eq!(fake::calls_of("view_alloc").len(), 1, "{what}");
        assert_eq!(views::gpu_address_with(&t, p.tex), memory_at, "{what}");
        fake::reset();
        assert_eq!(release_with(&t, p.tex), Ok(0), "{what}");
        assert!(fake::said().is_empty(), "{what}: the layer is told nothing");
        assert_eq!(fake::calls_of("release_parts").len(), 1, "{what}");
    }

    fake::clear();
    let (mut memory, mut t, placed) = setup();
    t.layer.can_hold = streamed::can_hold;
    fake::answer("d3d_desc", |a| {
        describe(a[0] as usize, 2, (133, 1), 29, 1);
        0
    });
    let p = placing(&mut memory, 0x40, 1);
    assert_eq!(init_loaded_with(&t, p.tex, 0), Ok(p.tex as u64));
    let said = fake::said();
    let [Said::HandOutLoaded { desc, .. }] = &said[..] else {
        panic!("a 1D texture handed out, nothing counted: {said:?}");
    };
    assert_eq!((desc[0], desc[4], desc[8]), (2, 133, 29), "the colour table's");
    let handle = streamed::HANDLE | 1;
    assert_eq!(placed.borrow()[..], [(handle, 0x40)], "placed at the handle");
    // SAFETY: the texture's memory field.
    assert_eq!(unsafe { get::<u64>(p.tex + 0x18) }, handle);

    fake::clear();
    let (mut memory, t, _) = setup();
    let p = placing(&mut memory, 0x40, 1);
    init_loaded_with(&t, p.tex, 0).expect("transcribed");
    let asked = fake::layer(|l| l.asked_hold.clone());
    let Said::HandOutLoaded { desc, .. } = &fake::said()[0] else {
        panic!("a loaded hand-out: {:?}", fake::said());
    };
    assert_eq!(asked, [*desc]);
}

fn releasing(memory: &mut Memory, memory_at: u64, flags: u16) -> usize {
    let tex = memory.alloc(0x80);
    // SAFETY: the tests' title memory.
    unsafe {
        put::<u16>(tex + 0x10, flags);
        put::<u32>(tex + 0x14, 0xD00D);
        put::<u64>(tex + 0x18, memory_at);
        put::<u64>(tex + 0x20, 0xAB00);
    }
    tex
}

#[test]
fn a_released_texture_gives_up_its_parts_and_its_loaded_handle() {
    let (mut memory, t, _) = setup();
    fake::layer(|l| {
        l.kinds.insert(H, Kind::Loaded);
    });
    locked(&t.state.ramp).insert(H, Arc::from(vec![1u8]));
    let tex = releasing(&mut memory, H, 0x41);
    let parts = Rc::new(RefCell::new(Vec::new()));
    let seen = parts.clone();
    fake::answer("release_parts", move |a| {
        *seen.borrow_mut() = (0..0x18)
            .map(|i| unsafe { get::<u8>(a[0] as usize + i) })
            .collect();
        0
    });
    assert_eq!(release_with(&t, tex), Ok(0));
    let parts = parts.borrow();
    assert_eq!(parts[..8], 0xAB00u64.to_le_bytes(), "the resource object");
    assert_eq!(parts[8..16], [0; 8], "no owned memory (flag 4 clear)");
    assert_eq!(parts[0x10..0x14], 0xD00Du32.to_le_bytes());
    assert_eq!((parts[0x14], parts[0x15]), (1, 1), "flags & 3, flag 0x40");
    // SAFETY: the texture's fields.
    unsafe {
        assert_eq!(get::<u64>(tex + 0x20), 0);
        assert_eq!(get::<u64>(tex + 0x18), H, "left as the title leaves it");
    }
    assert!(matches!(fake::said()[..], [Said::Release(H)]));
    assert!(
        locked(&t.state.ramp).is_empty(),
        "the ramp's image of it goes"
    );
}

#[test]
fn a_released_texture_at_an_address_or_a_mip_handle_tells_the_layer_nothing() {
    let (mut memory, t, _) = setup();
    fake::layer(|l| {
        l.kinds.insert(H, Kind::Whole);
    });
    release_with(&t, releasing(&mut memory, 0x9_0000, 0)).expect("transcribed");
    release_with(&t, releasing(&mut memory, H, 0)).expect("transcribed");
    assert!(fake::said().is_empty());
    assert_eq!(fake::calls_of("release_parts").len(), 2);
}

#[test]
fn an_owned_textures_address_is_asked_and_a_private_depth_reservation_freed() {
    let (mut memory, t, _) = setup();
    let resource = fake::object(&mut memory, 0x58, fake::resource_address_fn());
    fake::answer("resource_address", |_| 0x6_0000);
    fake::answer("cpu_address_of", |a| a[0] + 0x100);
    // SAFETY: the import slot of `VirtualFree`.
    unsafe { put::<usize>(t.m.globals.virtual_free, fake::virtual_free_fn()) };
    let tex = releasing(&mut memory, 0x5_0000, 4);
    // SAFETY: the texture's resource, bind and flags.
    unsafe {
        put::<usize>(tex + 0x20, resource);
        put::<u8>(tex + 0xE, 0x40);
        put::<u8>(tex + 0x45, 4);
    }
    release_with(&t, tex).expect("transcribed");
    assert_eq!(fake::calls_of("resource_address"), [vec![resource as u64]]);
    assert_eq!(
        fake::calls_of("cpu_address_of"),
        [vec![0x5_0000, resource as u64]]
    );
    assert_eq!(fake::calls_of("virtual_free"), [vec![0x5_0100, 0, 0x8000]]);
}

#[test]
fn a_release_of_a_flag_0x40_texture_with_memory_is_a_branch_not_transcribed() {
    let (mut memory, t, _) = setup();
    let tex = releasing(&mut memory, 0x5_0000, 0);
    // SAFETY: the texture's description flags.
    unsafe { put::<u8>(tex + 0x44, 0x40) };
    assert_eq!(release_with(&t, tex).map_err(|u| u.at), Err(0x4FB_0508));
    assert!(fake::calls_of("release_parts").is_empty());
}

#[test]
fn a_readers_texture_is_loaded_at_a_loaded_handle_and_stops_at_a_mip_one() {
    let (mut memory, t, _) = setup();
    fake::layer(|l| {
        l.kinds.insert(H, Kind::Loaded);
        l.kinds.insert(H + 1, Kind::InPlace);
    });
    let at = |memory: &mut Memory, m: u64| releasing(memory, m, 0);
    let (title, loaded, mip) = (
        at(&mut memory, 0x7000),
        at(&mut memory, H),
        at(&mut memory, H + 1),
    );
    for tex in [title, loaded, mip] {
        // SAFETY: no resource object: the memory field is the address.
        unsafe { put::<u64>(tex + 0x20, 0) };
    }
    assert_eq!(loaded_handle(&t, 0, Reader::Fill, 1), Ok(None));
    assert_eq!(loaded_handle(&t, title, Reader::Fill, 1), Ok(None));
    assert_eq!(loaded_handle(&t, loaded, Reader::Fill, 1), Ok(Some(H)));
    assert_eq!(
        loaded_handle(&t, mip, Reader::WindLevels, 0x97_83AA).map_err(|u| u.at),
        Err(0x97_83AA)
    );
    assert!(matches!(
        fake::said()[..],
        [Said::Note(Note::MipAtReader(Reader::WindLevels))]
    ));
    fake::reset();
    let dead = at(&mut memory, H + 2);
    // SAFETY: no resource object.
    unsafe { put::<u64>(dead + 0x20, 0) };
    assert_eq!(
        loaded_handle(&t, dead, Reader::BcLevel0, 0x56E_19AE).map_err(|u| u.at),
        Err(0x56E_19AE)
    );
    assert!(matches!(
        fake::said()[..],
        [Said::Note(Note::StaleAtReader(Reader::BcLevel0))]
    ));
}

#[test]
fn a_plain_image_is_copied_into_a_layout_of_its_measures_and_cut_to_another() {
    let image = fake::plain(4, 2, 4, 1);
    let same = Measures {
        row: 16,
        slice: 32,
        rows: 2,
        depth: 1,
    };
    let mut out = vec![0u8; 32];
    // SAFETY: `out`'s 32 bytes.
    assert!(unsafe { lay_out(&image, same, out.as_mut_ptr(), out.len(), "a test") });
    assert_eq!(out, image.bytes);
    let wider = Measures {
        row: 20,
        slice: 40,
        rows: 2,
        depth: 1,
    };
    let mut out = vec![0u8; 40];
    // SAFETY: as above, 40 bytes.
    assert!(
        !unsafe { lay_out(&image, wider, out.as_mut_ptr(), out.len(), "a test") },
        "other measures: the caller counts them"
    );
    assert_eq!(out[..16], image.bytes[..16]);
    assert_eq!(out[16..20], [0; 4]);
    assert_eq!(
        out[20..36],
        image.bytes[16..32],
        "the second row at the layout's pitch"
    );
}

fn c3_measures() {
    fn bits(format: u64) -> u64 {
        match format {
            71 => 4,
            77 | 98 => 8,
            28 => 32,
            other => panic!("format {other}"),
        }
    }
    fn extent(e: u64, format: u64, level: u64) -> u64 {
        let m = if block_format(format as u8) { 3 } else { 0 };
        let e = (e >> level).max(1);
        (e + m) & !m
    }
    fake::answer("bits_per_element", |a| bits(a[0]));
    fake::answer("level_extent", |a| extent(a[0], a[1], a[2]));
    fake::answer("row_pitch", |a| (extent(a[0], a[1], a[2]) * bits(a[1])) >> 3);
    fake::answer("slice_pitch", |a| {
        // SAFETY: the description block ours handed the stand-in.
        let (w, h, f) = unsafe {
            (
                u64::from(get::<u16>(a[0] as usize)),
                u64::from(get::<u16>(a[0] as usize + 2)),
                u64::from(get::<u8>(a[0] as usize + 7)),
            )
        };
        (extent(w, f, a[1]) * extent(h, f, a[1]) * bits(f)) >> 3
    });
    fake::answer("level_depth", |a| {
        if a[1] == 3 { (a[0] >> a[2]).max(1) } else { 1 }
    });
}

fn layout_of(t: &At, width: u16, height: u16, format: u8, level: u32) -> &'static PlainLayout {
    let mut block = Block::<32>::new();
    block.u16(0, width);
    block.u16(2, height);
    block.u16(4, 1);
    block.0[6] = 1;
    block.0[7] = format;
    block.0[0xA] = 7;
    block.u32(16, level);
    // SAFETY: the block's 32 bytes; the object lives for the process.
    unsafe { &*(plain_layout(t, block.at()) as *const PlainLayout) }
}

#[test]
fn the_layout_objects_measures_are_the_titles_plain_ones() {
    let (_memory, t, _) = setup();
    c3_measures();
    let cases = [
        (64, 64, 71, 0, (128, 16, 2048)),
        (64, 64, 71, 5, (8, 1, 8)),
        (64, 64, 71, 6, (8, 1, 8)),
        (64, 64, 77, 0, (256, 16, 4096)),
        (6, 6, 98, 1, (16, 1, 16)),
        (1, 1, 98, 0, (16, 1, 16)),
        (100, 4, 28, 0, (400, 4, 1600)),
        (256, 256, 28, 8, (4, 1, 4)),
    ];
    for (w, h, f, level, (row, rows, slice)) in cases {
        let l = layout_of(&t, w, h, f, level);
        assert_eq!(
            (l.row, l.rows, l.measures().slice),
            (row, rows, slice),
            "{w}x{h} format {f} level {level}"
        );
        assert_eq!(l.level, level);
        assert_eq!(l.size, u64::from(slice), "one depth slice");
    }
}

#[test]
fn the_layout_objects_vtable_answers_for_its_plain_image() {
    let (_memory, t, _) = setup();
    c3_measures();
    let bc1 = layout_of(&t, 64, 64, 71, 0);
    let vt = bc1.vtable;
    assert_eq!(
        (vt.texel_offset)(bc1, 3, 2, 0, 0),
        3 * 8 + 2 * 128,
        "blocks of eight bytes"
    );
    assert_eq!((vt.bytes_per_element)(bc1), 0, "4 bits / 8, as the title's");
    assert_eq!((vt.plain_size)(bc1), 2048);
    assert_eq!((vt.slice_size)(bc1), 2048);
    let o = (vt.destroy)(bc1 as *const _ as *mut PlainLayout, 1);
    assert_eq!(
        o as *const PlainLayout, bc1 as *const PlainLayout,
        "kept for the process"
    );
    let rgba = layout_of(&t, 100, 4, 28, 0);
    assert_eq!((rgba.vtable.texel_offset)(rgba, 5, 1, 0, 0), 5 * 4 + 400);
    assert_eq!((rgba.vtable.linear_offset)(rgba, 5, 1, 0), 5 * 4 + 400);
    let from: Vec<u8> = (0..1600u32).map(|i| i as u8).collect();
    let mut to = vec![0u8; 1600];
    assert_eq!(
        (rgba.vtable.detile_copy)(rgba, to.as_mut_ptr(), from.as_ptr()),
        1
    );
    assert_eq!(to, from);
    assert_eq!(std::mem::offset_of!(LayoutVtable, texel_offset), 16);
    assert_eq!(std::mem::offset_of!(LayoutVtable, linear_offset), 24);
    assert_eq!(std::mem::offset_of!(LayoutVtable, plain_size), 56);
}
