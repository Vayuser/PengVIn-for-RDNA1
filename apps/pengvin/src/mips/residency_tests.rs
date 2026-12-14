use std::cell::RefCell;
use std::rc::Rc;

use super::super::fake::{self, Memory, Said};
use super::super::tests::ClassImage;
use super::*;

const H: u64 = streamed::HANDLE | 0x77;

struct Scene {
    memory: Memory,
    t: At,
    texinfo: usize,
    slot: Slot,
    class: usize,
}

fn texture(memory: u64) -> u64 {
    let at = Box::leak(Box::new([0u64; 16])).as_mut_ptr() as usize;
    set_memory(at as u64, memory);
    at as u64
}

fn scene(image: ClassImage) -> Scene {
    let mut memory = Memory::new();
    let m = fake::mips(&mut memory);
    let t = fake::at_over(m);
    let class = image.write(&t);
    let slots = memory.alloc(16 * 4);
    let texinfo = memory.alloc(16);
    // SAFETY: the tests' title memory: the slots global, the texinfo, the class's description.
    unsafe {
        put::<usize>(t.m.globals.slots, slots);
        put::<u32>(texinfo, image.key);
        put::<u8>(texinfo + 4, 2);
        put::<u16>(texinfo + 6, 1);
        put::<u16>(class + 8 + 4, 1);
        put::<u8>(class + 8 + 6, 1);
        put::<u8>(class + 8 + 0xA, 4);
    }
    fake::answer("round_size", |a| a[0]);
    fake::answer("name_hash", |_| 0x1234);
    fake::answer("issued_seq", |_| 77);
    fake::answer("d3d_desc", |a| {
        // SAFETY: the 56-byte block ours handed the stand-in.
        unsafe {
            put::<u32>(a[0] as usize, 3);
            put::<u32>(a[0] as usize + 32, 71);
        }
        0
    });
    Scene {
        memory,
        slot: Slot(slots + 16),
        t,
        texinfo,
        class,
    }
}

fn creating() -> Rc<RefCell<Vec<(u64, u64)>>> {
    let placed = Rc::new(RefCell::new(Vec::new()));
    let seen = placed.clone();
    fake::answer("create_texture", move |a| {
        // SAFETY: the placement block ours handed the stand-in.
        let (address, view) = unsafe {
            (
                get::<u64>(a[4] as usize + 0x10),
                get::<u64>(a[4] as usize + 0x18),
            )
        };
        seen.borrow_mut().push((address, view));
        texture(address)
    });
    placed
}

fn job(s: &mut Scene, entries: &[(u64, u64)], pages_in: i32) -> (usize, Vec<Entry>) {
    let job = s.memory.alloc(0x80);
    let ring = s.memory.alloc(0x18);
    let slots = s.memory.alloc(16 * (entries.len() + 1));
    let texinfo = s.texinfo as u64;
    // SAFETY: the tests' title memory.
    unsafe {
        for (i, (levels, memory)) in entries.iter().enumerate() {
            put::<u64>(slots + 16 * i, levels | texinfo);
            put::<u64>(slots + 16 * i + 8, *memory);
        }
        put::<usize>(ring, slots);
        put::<u32>(ring + 0x10, entries.len() as u32 + 1);
        put::<usize>(job + 0x60, ring);
        put::<u32>(job + 0x68, 0);
        put::<u32>(job + 0x6C, entries.len() as u32);
        put::<i32>(job + 0x78, pages_in);
        put::<usize>(s.t.m.globals.jobs_pending, job);
    }
    let ring = (0..entries.len()).map(|i| Entry(slots + 16 * i)).collect();
    (job, ring)
}

fn levels(cur: u64, w: u64) -> u64 {
    w << 61 | cur
}

fn handed_out() -> Vec<Range> {
    fake::said()
        .into_iter()
        .filter_map(|s| match s {
            Said::HandOut(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn reads_into() -> Vec<(u64, u64, u64)> {
    fake::said()
        .into_iter()
        .filter_map(|s| match s {
            Said::ReadInto(h, o, l) => Some((h, o, l)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_first_whole_residency_hands_out_a_whole_handle_reads_its_set_and_stamps_the_job() {
    let mut s = scene(ClassImage::default());
    let placed = creating();
    let (job, ring) = job(&mut s, &[(levels(0, 2), 0)], 1);
    let seq = update(&s.t, job).expect("transcribed");
    assert_eq!(seq, 77, "the reader's issued sequence");
    // SAFETY: the job's stamp and the lists.
    unsafe {
        assert_eq!(get::<u64>(job + 0x58), 77);
        assert_eq!(
            get::<usize>(s.t.m.globals.jobs_pending),
            0,
            "the next pending job"
        );
        assert_eq!(
            get::<usize>(s.t.m.globals.jobs_reading),
            job,
            "the reading list was empty"
        );
        assert_eq!(get::<usize>(s.t.m.globals.jobs_reading_tail), job);
    }
    let ranges = handed_out();
    assert_eq!(ranges.len(), 1);
    let r = ranges[0];
    assert_eq!(r.kind, Kind::Whole);
    assert_eq!(
        (r.first, r.size),
        (2, 0x2000),
        "two levels of four, entry 2's two pages"
    );
    assert_eq!((r.levels, r.slices, r.shifted), (4, 1, false));
    assert_eq!(
        (r.desc[0], r.desc[8]),
        (3, 71),
        "the title's description of the class"
    );
    assert_eq!(r.texinfo, s.texinfo);
    assert_eq!(r.class as u32, 3);
    let handle = streamed::HANDLE | 1;
    assert_eq!(
        placed.borrow()[0],
        (handle, 8 << 12),
        "placed at the handle, a view of the class's size"
    );
    let create = &fake::calls_of("create_texture")[0];
    assert_eq!(create[..4], [0x1234, s.class as u64 + 8, 1, 2]);
    assert_eq!((create[5], create[6], create[8], create[9]), (8, 0, 0, 0));
    let texture = ring[0].memory();
    assert_eq!(
        memory(texture),
        handle,
        "the entry holds the new texture, placed at the handle"
    );
    assert_eq!(s.slot.texture(), texture, "the slot takes the texture");
    assert_eq!(reads_into(), [(handle, 0, 0x2000)]);
    assert!(matches!(fake::said().last(), Some(Said::Issued(h)) if *h == handle));
    let read = &fake::calls_of("read")[0];
    assert_eq!((read[3], read[4]), (0, 0x2000));
    assert_eq!(fake::calls_of("pool_release"), [vec![0x1_0000 - 0x2000]]);
    assert_eq!(locked(&s.t.state.small).get(&handle), Some(&0x2000));
}

#[test]
fn a_whole_set_dropped_to_none_gives_its_handle_back_with_the_count_it_was_counted_at() {
    let mut s = scene(ClassImage::default());
    let t_ = texture(H);
    s.slot.set_texture(t_);
    s.slot.set_resident(2);
    locked(&s.t.state.small).insert(H, 0x1000);
    let (job, _) = job(&mut s, &[(levels(2, 0), 0)], 0);
    update(&s.t, job).expect("transcribed");
    assert!(
        fake::said()
            .iter()
            .any(|x| matches!(x, Said::Release(h) if *h == H))
    );
    assert_eq!(memory(t_), 0, "the texture's memory field cleared");
    assert_eq!(
        fake::calls_of("release_ref"),
        [vec![t_]],
        "nothing keeps the texture"
    );
    assert_eq!(s.slot.texture(), 0);
    assert_eq!(s.slot.resident(), 0);
    assert_eq!(fake::calls_of("pool_release"), [vec![0x1000]]);
    assert!(locked(&s.t.state.small).is_empty());
}

#[test]
fn a_first_in_place_residency_reads_its_levels_in_one_read_at_their_place() {
    let mut s = scene(ClassImage {
        n: 1,
        base: 0x100,
        ..Default::default()
    });
    let placed = creating();
    let (job, ring) = job(&mut s, &[(levels(0, 3), 0)], 0);
    update(&s.t, job).expect("transcribed");
    let r = handed_out()[0];
    assert_eq!(r.kind, Kind::InPlace);
    assert_eq!(
        (r.first, r.size, r.shifted),
        (1, 8 << 12, false),
        "the class's full size"
    );
    let handle = streamed::HANDLE | 1;
    assert_eq!(
        placed.borrow()[0],
        (handle, (8 << 12) - 0x100),
        "the view: size less the base"
    );
    assert_eq!(s.slot.texture(), ring[0].memory());
    assert_eq!(reads_into(), [(handle, 7 << 12, (4 + 4) << 12)]);
}

#[test]
fn an_in_place_growth_of_two_slices_reads_each_new_level_per_slice() {
    let mut s = scene(ClassImage {
        n: 1,
        slices: 2,
        stride: 0x10,
        ..Default::default()
    });
    s.slot.set_texture(texture(H));
    fake::answer("level_bytes", |_| 0x0003_1234);
    let (job, ring) = job(&mut s, &[(levels(2, 3), 0)], 0);
    update(&s.t, job).expect("transcribed");
    assert!(handed_out().is_empty(), "the slot texture's handle grows");
    assert_eq!(ring[0].memory(), 0, "the memory as it is");
    let said = fake::said();
    assert!(
        matches!(said[0], Said::SetLevels(h, 1) if h == H),
        "{said:?}"
    );
    assert_eq!(
        fake::calls_of("level_bytes"),
        [vec![3, 1]],
        "entry 1's bytes of the class"
    );
    assert_eq!(
        reads_into(),
        [(H, 4 << 12, 0x3_0000), (H, (4 + 0x10) << 12, 0x3_0000)]
    );
    let reads = fake::calls_of("read");
    assert_eq!(
        (reads[0][1], reads[1][1]),
        (0, 0x3_0000),
        "the second slice further into the entry"
    );
    assert!(matches!(said.last(), Some(Said::Issued(h)) if *h == H));
}

#[test]
fn an_in_place_drop_to_fewer_levels_shrinks_the_handles_level_set() {
    let mut s = scene(ClassImage {
        n: 1,
        ..Default::default()
    });
    s.slot.set_texture(texture(H));
    s.slot.set_resident(3);
    let (job, _) = job(&mut s, &[(levels(3, 2), 0)], 0);
    update(&s.t, job).expect("transcribed");
    let said = fake::said();
    assert!(
        matches!(said[..], [Said::SetLevels(H, 2), Said::Issued(H)]),
        "{said:?}"
    );
    assert_eq!(s.slot.resident(), 2);
    assert!(fake::calls_of("read").is_empty(), "a drop reads nothing");
}

#[test]
fn a_drop_to_a_coarser_whole_set_is_read_again_whole_by_the_update() {
    let mut s = scene(ClassImage::default());
    let (job, ring) = job(&mut s, &[(levels(2, 1), H)], 0);
    update(&s.t, job).expect("transcribed");
    let handle = streamed::HANDLE | 1;
    let r = handed_out()[0];
    assert_eq!((r.kind, r.first, r.size), (Kind::Whole, 3, 0x1000));
    assert_eq!(ring[0].memory(), handle, "the job keeps the new handle");
    assert_eq!(reads_into(), [(handle, 0, 0x1000)]);
    assert_eq!(s.slot.requested(), 1);
}

#[test]
fn a_texture_the_title_could_not_create_is_a_branch_not_transcribed() {
    let mut s = scene(ClassImage::default());
    fake::answer("create_texture", |_| 0);
    let (job, _) = job(&mut s, &[(levels(0, 2), 0)], 0);
    assert_eq!(
        update(&s.t, job),
        Err(Unreached {
            at: 0x12_3060,
            what: "tex_create gave no texture for a mip slot",
            refused: None,
        })
    );
}

#[test]
fn the_old_whole_range_is_released_at_the_count_it_was_counted_at_and_the_view_moves() {
    for late in [false, true] {
        let s = scene(ClassImage {
            late_view: late,
            ..Default::default()
        });
        let t_ = texture(0);
        s.slot.set_texture(t_);
        s.slot.pending().store(1, Ordering::SeqCst);
        locked(&s.t.state.small).insert(H, 0x2000);
        let entry =
            Entry(Box::leak(Box::new([levels(2, 1) | s.texinfo as u64, H])).as_ptr() as usize);
        assert_eq!(release_levels_with(&s.t, s.texinfo, entry), 0);
        assert_eq!((s.slot.requested(), s.slot.resident()), (1, 1));
        if late {
            assert_eq!(fake::calls_of("set_min_mip"), [vec![t_, 2, 3]]);
        } else {
            assert_eq!(
                fake::calls_of("slot_set_min_mip"),
                [vec![1, 3]],
                "slot 1 from entry 3"
            );
        }
        assert!(
            fake::said()
                .iter()
                .any(|x| matches!(x, Said::Release(h) if *h == H))
        );
        assert_eq!(fake::calls_of("pool_release"), [vec![0x2000]]);
        fake::reset();
    }
}

#[test]
fn an_old_whole_range_that_is_no_handle_counts_only_a_large_size() {
    let s = scene(ClassImage::default());
    let entry =
        Entry(Box::leak(Box::new([levels(2, 1) | s.texinfo as u64, 0x5000])).as_ptr() as usize);
    release_levels_with(&s.t, s.texinfo, entry);
    assert!(
        fake::calls_of("pool_release").is_empty(),
        "a small size is not known to be counted"
    );
    assert!(fake::said().is_empty(), "nothing released");
    fake::answer("round_size", |_| 0x1_0000);
    release_levels_with(&s.t, s.texinfo, entry);
    assert_eq!(fake::calls_of("pool_release"), [vec![0x1_0000]]);
}

#[test]
fn the_old_in_place_memory_is_released_with_its_pages_counted_back() {
    let s = scene(ClassImage {
        n: 1,
        ..Default::default()
    });
    s.slot.pending().store(2, Ordering::SeqCst);
    let entry = Entry(Box::leak(Box::new([levels(2, 1) | s.texinfo as u64, H])).as_ptr() as usize);
    release_levels_with(&s.t, s.texinfo, entry);
    assert_eq!(
        s.slot.pending().load(Ordering::SeqCst),
        1,
        "one load still pending: no view moved"
    );
    assert!(fake::calls_of("slot_set_min_mip").is_empty());
    assert!(matches!(fake::said()[..], [Said::Release(H)]));
    assert_eq!(fake::calls_of("pool_release"), [vec![0x1_0000]]);
}

#[test]
fn release_ready_asks_the_layer_only_of_a_handle_whose_reads_matter() {
    let s = scene(ClassImage::default());
    fake::layer(|l| {
        l.pending.insert(H);
    });
    assert_eq!(
        release_ready_with(&s.t, 3, levels(0, 2), H),
        1,
        "nothing resident"
    );
    assert_eq!(
        release_ready_with(&s.t, 3, levels(2, 1), H),
        0,
        "a read to land"
    );
    assert_eq!(
        release_ready_with(&s.t, 3, levels(2, 1), H + 1),
        1,
        "landed"
    );
    assert_eq!(
        release_ready_with(&s.t, 3, levels(2, 1), 0x9000),
        1,
        "no handle: said, ready"
    );
    let in_place = scene(ClassImage {
        key: 4,
        n: 1,
        ..Default::default()
    });
    assert_eq!(
        release_ready_with(&in_place.t, 4, levels(3, 2), H),
        1,
        "in place to in place"
    );
    let asked: Vec<_> = fake::said()
        .into_iter()
        .map(|x| match x {
            Said::ReadsPending(h) => h,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(asked, [H, H + 1]);
}

#[test]
fn drop_ready_asks_of_the_slot_textures_handle() {
    let s = scene(ClassImage::default());
    s.slot.set_texture(texture(H));
    fake::layer(|l| {
        l.pending.insert(H);
    });
    assert_eq!(drop_ready_with(&s.t, s.texinfo, levels(0, 0)), 1);
    assert_eq!(
        drop_ready_with(&s.t, s.texinfo, levels(2, 1)),
        1,
        "a whole set to some levels"
    );
    assert_eq!(
        drop_ready_with(&s.t, s.texinfo, levels(2, 0)),
        0,
        "its read still to land"
    );
    let none = scene(ClassImage {
        n: 1,
        slices: 0,
        ..Default::default()
    });
    assert_eq!(
        drop_ready_with(&none.t, none.texinfo, levels(3, 2)),
        1,
        "no slices to unmap"
    );
    s.slot.set_texture(texture(0x8000));
    assert_eq!(
        drop_ready_with(&s.t, s.texinfo, levels(2, 0)),
        1,
        "no handle: said, ready"
    );
    assert_eq!(fake::said().len(), 1);
}

#[test]
fn a_whole_swap_in_moves_the_handle_into_the_texture_and_the_old_memory_into_the_job() {
    let s = scene(ClassImage::default());
    let old = streamed::HANDLE | 5;
    let t_ = texture(old);
    // SAFETY: the texture's word +0xC.
    unsafe { put::<u16>(t_ as usize + 0xC, 0xA123) };
    s.slot.set_texture(t_);
    s.slot.set_requested(1);
    s.slot.set_resident(1);
    let entry = Entry(Box::leak(Box::new([levels(2, 1) | s.texinfo as u64, H])).as_ptr() as usize);
    swap_levels(&s.t, s.texinfo, entry);
    assert_eq!(memory(t_), H);
    assert_eq!(entry.memory(), old, "kept as it is for the release");
    // SAFETY: as above.
    unsafe {
        assert_eq!(get::<u16>(t_ as usize + 0xC), 0xA400);
        assert_eq!(
            get::<u32>(t_ as usize + 8),
            0x1000 >> 10,
            "entry 3's page, in KiB"
        );
    }
    assert_eq!(s.slot.pending().load(Ordering::SeqCst), 1);
    assert_eq!(fake::calls_of("set_min_mip"), [vec![t_, 2, 3]]);
    assert!(fake::said().is_empty(), "the layer is not told");
}

#[test]
fn a_first_residencys_swap_in_takes_the_wanted_levels() {
    let s = scene(ClassImage {
        late_view: true,
        ..Default::default()
    });
    let t_ = texture(H);
    s.slot.set_texture(t_);
    let entry = Entry(Box::leak(Box::new([levels(0, 2) | s.texinfo as u64, t_])).as_ptr() as usize);
    swap_levels(&s.t, s.texinfo, entry);
    assert_eq!((s.slot.requested(), s.slot.resident()), (2, 2));
    assert_eq!(entry.memory(), 0);
    assert_eq!(memory(t_), H, "the texture's memory as it is");
    assert_eq!(
        fake::calls_of("set_min_mip"),
        [vec![t_, 2, 2]],
        "no old memory: the view now"
    );
}

#[test]
fn a_slot_freed_gives_its_whole_handle_back_counted_or_its_in_place_one_uncounted() {
    let s = scene(ClassImage::default());
    let t_ = texture(H);
    s.slot.set_texture(t_);
    s.slot.set_requested(2);
    locked(&s.t.state.small).insert(H, 0x3000);
    fake::answer("requested_bytes", |_| 0x3000);
    let field = s.slot.0;
    assert_eq!(
        slot_free_memory_with(&s.t, s.texinfo, field),
        t_,
        "the texture returned"
    );
    assert_eq!(fake::calls_of("requested_bytes"), [vec![3, 1]]);
    assert_eq!(fake::calls_of("pool_release"), [vec![0x3000]]);
    assert_eq!(memory(t_), 0);
    assert_eq!(s.slot.texture(), 0, "the field cleared");
    assert_eq!(fake::calls_of("push_free"), [vec![s.texinfo as u64]]);
    fake::reset();
    let t_ = texture(H);
    s.slot.set_texture(t_);
    s.slot.set_requested(3);
    slot_free_memory_with(&s.t, s.texinfo, field);
    assert!(matches!(fake::said()[..], [Said::Release(H)]));
    assert!(
        fake::calls_of("pool_release").is_empty(),
        "in place: no count"
    );
    assert_eq!(memory(t_), 0);
}

#[test]
fn the_cpu_readers_texture_is_known_by_its_name_hash_until_its_release() {
    let s = scene(ClassImage::default());
    let hash = s.t.m.globals.readback_hash;
    let class = s.t.class(s.texinfo);
    let mut counter = 0;
    let handle = hand_out_whole(&s.t, s.texinfo, class, 2, 0x1_0000, hash, &mut counter);
    assert_eq!(counter, 0, "a large range is the title's count");
    assert!(locked(&s.t.state.cpu_read).contains(&handle));
    assert_eq!(release_whole(&s.t, handle, 0x1_0000), None);
    assert!(locked(&s.t.state.cpu_read).is_empty());
}

#[test]
fn small_hand_outs_with_the_layer_out_of_indices_and_their_releases_leave_the_count_as_it_was() {
    let s = scene(ClassImage::default());
    let class = s.t.class(s.texinfo);
    let hash = s.t.m.globals.readback_hash;
    let mut counter = 0i32;
    let mut given = Vec::new();
    for (size, out) in [(0x2000, true), (0x3000, true), (0x1000, false), (0x5000, true)] {
        if out {
            fake::layer(|l| l.next = Some(streamed::HANDLE));
        }
        let handle = hand_out_whole(&s.t, s.texinfo, class, 2, size, hash, &mut counter);
        assert_eq!(handle == streamed::HANDLE, out);
        given.push((handle, size));
    }
    assert_eq!(counter, 0x1000, "only the real handle is counted");
    assert_eq!(
        locked(&s.t.state.small).clone(),
        HashMap::from([(streamed::HANDLE | 1, 0x1000)]),
        "no placeholder has an entry"
    );
    assert!(
        !locked(&s.t.state.cpu_read).contains(&streamed::HANDLE),
        "nor is one the CPU reader's"
    );
    for (handle, size) in given {
        if let Some(bytes) = release_whole(&s.t, handle, size) {
            counter -= bytes as i32;
        }
    }
    assert_eq!(counter, 0, "the count where it began");
    assert!(locked(&s.t.state.small).is_empty());
    let releases: Vec<u64> = fake::said()
        .into_iter()
        .filter_map(|x| match x {
            Said::Release(h) => Some(h),
            _ => None,
        })
        .collect();
    assert_eq!(
        releases,
        [streamed::HANDLE | 1],
        "a placeholder names no record"
    );
    release_in_place(&s.t, streamed::HANDLE);
    assert_eq!(fake::said().len(), 5, "four hand-outs, one release: nothing more");
}

#[test]
fn a_cube_in_a_whole_range_is_shifted_and_a_volume_is_one_slice() {
    let s = scene(ClassImage::default());
    let class = s.t.class(s.texinfo);
    let d = class.desc();
    // SAFETY: the class's description.
    unsafe {
        put::<u16>(d + 4, 6);
        put::<u8>(d + 6, 2);
        put::<u8>(d + 0xA, 5);
    }
    hand_out(&s.t, Kind::Whole, s.texinfo, class, 1, 0x1000, 0);
    hand_out(&s.t, Kind::Whole, s.texinfo, class, 4, 0x1000, 0);
    hand_out(&s.t, Kind::InPlace, s.texinfo, class, 1, 0x1000, 0);
    // SAFETY: as above.
    unsafe {
        put::<u16>(d + 4, 4);
        put::<u8>(d + 6, 3);
    }
    hand_out(&s.t, Kind::Whole, s.texinfo, class, 1, 0x1000, 0);
    let r = handed_out();
    assert_eq!(
        (r[0].shifted, r[0].slices, r[0].levels),
        (true, 6, 5),
        "six faces"
    );
    assert!(!r[1].shifted, "from its last level");
    assert!(!r[2].shifted, "in place");
    assert_eq!(
        (r[3].shifted, r[3].slices),
        (false, 1),
        "a volume's depth is one piece"
    );
}

#[test]
fn a_range_is_handed_out_by_its_texinfos_name_hash() {
    let mut s = scene(ClassImage::default());
    let _placed = creating();
    let (job, _) = job(&mut s, &[(levels(0, 2), 0)], 1);
    update(&s.t, job).expect("transcribed");
    let handle = streamed::HANDLE | 1;
    assert_eq!(
        fake::layer(|l| l.contents.get(&handle).copied()),
        Some(0x1234),
        "the hand-out names the texture by tex_mip_texinfo_name_hash"
    );
    assert_eq!(reads_into(), [(handle, 0, 0x2000)], "nothing kept: read");
}

#[test]
fn a_change_the_kept_store_answered_asks_no_read_and_is_issued() {
    let mut s = scene(ClassImage::default());
    let handle = streamed::HANDLE | 1;
    fake::layer(|l| {
        l.answered.insert(handle);
    });
    let _placed = creating();
    let (job, _) = job(&mut s, &[(levels(0, 2), 0)], 1);
    update(&s.t, job).expect("transcribed");
    assert_eq!(handed_out().len(), 1);
    assert!(reads_into().is_empty(), "no destination asked");
    assert!(
        fake::calls_of("read").is_empty(),
        "the title's read not made"
    );
    assert!(matches!(fake::said().last(), Some(Said::Issued(h)) if *h == handle));
}

#[test]
fn an_answered_in_place_change_reads_nothing_at_its_commit() {
    let mut s = scene(ClassImage {
        n: 1,
        base: 0x100,
        ..Default::default()
    });
    let handle = streamed::HANDLE | 1;
    fake::layer(|l| l.answered.insert(handle));
    let _placed = creating();
    let (job, _) = job(&mut s, &[(levels(0, 3), 0)], 0);
    update(&s.t, job).expect("transcribed");
    assert_eq!(handed_out()[0].kind, Kind::InPlace);
    assert!(reads_into().is_empty());
    assert!(fake::calls_of("read").is_empty());
    assert!(
        fake::said()
            .iter()
            .any(|x| matches!(x, Said::Issued(h) if *h == handle))
    );
}

#[test]
fn the_cpu_readers_texture_is_handed_out_unnamed() {
    let s = scene(ClassImage::default());
    let hash = s.t.m.globals.readback_hash;
    let class = s.t.class(s.texinfo);
    let mut counter = 0;
    let handle = hand_out_whole(&s.t, s.texinfo, class, 2, 0x1_0000, hash, &mut counter);
    assert!(
        fake::layer(|l| !l.contents.contains_key(&handle)),
        "the store keeps no texture the title reads back"
    );
}
