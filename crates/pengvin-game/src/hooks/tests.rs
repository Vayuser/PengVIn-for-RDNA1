use super::*;

struct Synthetic(Vec<u8>);

impl Synthetic {
    fn of(hooks: &Hooks) -> Self {
        let mut image = vec![
            0u8;
            hooks
                .checks()
                .iter()
                .map(|c| c.rva + c.expect.len())
                .max()
                .unwrap()
        ];
        for c in hooks.checks() {
            image[c.rva..c.rva + c.expect.len()].copy_from_slice(c.expect);
        }
        Self(image)
    }
}

impl Image for Synthetic {
    fn bytes_at(&self, rva: usize, len: usize) -> Option<&[u8]> {
        self.0.get(rva..rva.checked_add(len)?)
    }
}

fn retail() -> &'static Hooks {
    hooks(crate::RETAIL_BLAKE3).expect("a table for the retail build")
}

#[test]
fn the_table_is_for_the_retail_build_only() {
    assert!(hooks(&crate::RETAIL_BLAKE3.to_uppercase()).is_some());
    let image = Synthetic::of(retail());
    let other = "0".repeat(64);
    assert_eq!(
        for_build(&other, &image).unwrap_err(),
        HookError::UnknownBuild { blake3: other }
    );
    assert!(for_build(crate::RETAIL_BLAKE3, &image).is_ok());
}

#[test]
fn one_wrong_byte_refuses_and_names_the_entry() {
    let hooks = retail();
    let mut image = Synthetic::of(hooks);
    let broken = hooks.stream_pager.unwrap().alloc_map;
    image.0[broken.rva + 2] ^= 0xFF;
    let HookError::Mismatch(all) = hooks.verify(&image).unwrap_err() else {
        panic!("a mismatch")
    };
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].group, all[0].entry.as_str(), all[0].rva),
        ("stream_pager", "alloc_map", broken.rva)
    );
    assert_eq!(all[0].expected, broken.entry);
    assert!(all[0].to_string().starts_with("stream_pager.alloc_map at "));
}

#[test]
fn bytes_the_image_does_not_have_are_a_mismatch() {
    let hooks = retail();
    let image = Synthetic(Vec::new());
    let HookError::Mismatch(all) = hooks.verify(&image).unwrap_err() else {
        panic!("a mismatch")
    };
    assert_eq!(all.len(), hooks.checks().len());
    assert!(all.iter().all(|m| m.found.is_none()));
}

#[test]
fn a_call_site_that_differs_is_named() {
    let hooks = retail();
    let mut image = Synthetic::of(hooks);
    let site = hooks.mips.unwrap().ramp_layout;
    image.0[site.rva + 4] ^= 0x01;
    let HookError::Mismatch(all) = hooks.verify(&image).unwrap_err() else {
        panic!("a mismatch")
    };
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].group, all[0].entry.as_str(), all[0].rva),
        ("mips", "ramp_layout", site.rva)
    );
    assert_eq!(all[0].expected, site.bytes);
}

#[test]
fn the_slot2_vtable_names_the_functions_replaced_and_its_calls_reach_theirs() {
    let s = retail().slot2.unwrap();
    let image = 0x1_4000_0000usize;
    let named: Vec<usize> = s.vtable.slots.iter().map(|(_, w)| u64::from_le_bytes(**w) as usize - image).collect();
    let replaced = [s.alloc_low, s.free, s.get_size, s.largest_free, s.alloc_high].map(|f| f.rva);
    assert_eq!(named, replaced);
    assert_eq!(s.vtable.slots.map(|(slot, _)| slot), [0, 2, 9, 16, 39]);
    assert_eq!(s.heap_call.target(), 0x5F3_FCC0, "XMemVirtualAlloc's import jump");
    assert_eq!(s.pipeline_cache_call.target(), 0x221_AD20, "grcGpuHeap_AllocPool2");
    // The lock every replaced function takes, through its RIP-relative lea.
    let lock = |f: Function, at: usize| {
        let d = i32::from_le_bytes(f.entry[at..at + 4].try_into().unwrap());
        (f.rva + at + 4).wrapping_add_signed(d as isize)
    };
    assert_eq!(lock(s.alloc_low, 12), 0x71B_FA88);
    assert_eq!(lock(s.alloc_high, 12), 0x71B_FA88);
    assert_eq!(lock(s.largest_free, 9), 0x71B_FA88);
}

#[test]
fn every_place_caller_calls_the_place_function_and_returns_where_the_other_table_names_it() {
    let p = retail().place_count.unwrap();
    let s = retail().streamed.unwrap();
    for c in p.callers {
        assert_eq!(c.call.target(), s.place.rva, "{:#x}", c.call.rva);
    }
    let mut calls: Vec<usize> = p.callers.iter().map(|c| c.call.rva).collect();
    calls.push(s.place_caller.rva);
    calls.sort_unstable();
    calls.dedup();
    assert_eq!(calls.len(), 31, "31 distinct calls, NV05's among them once");
    // The return addresses the other developer's caller table classifies (game_events.cpp
    // kPlacedCallers) and its post-fix-up patches bind (map types, meta data).
    let family_of = |ret: usize| {
        if ret == s.place_caller.rva + 5 {
            return Some(p.nv05_caller);
        }
        p.callers.iter().find(|c| c.call.rva + 5 == ret).map(|c| c.family)
    };
    for ret in [0x7_946CC, 0x2BA_EC89, 0x162_143C, 0x103_89C9, 0xCD_F78C, 0x582_EAC0, 0x54_BCDC, 0x50E_A7F8] {
        assert_eq!(family_of(ret), Some(PlaceFamily::Commit), "{ret:#x}");
    }
    for ret in [0x23C_55C8, 0x4B_2199] {
        assert_eq!(family_of(ret), Some(PlaceFamily::HostOnly), "{ret:#x}");
    }
    assert_eq!(family_of(0x46_59F2), Some(PlaceFamily::MapData));
    for ret in [0x4E8_B2B4, 0x222_1586] {
        assert_eq!(family_of(ret), Some(PlaceFamily::PostFixup), "{ret:#x}");
    }
    let counted = |f| p.callers.iter().filter(|c| c.family == f).count();
    assert_eq!(counted(PlaceFamily::Other), 18);
    // The fix-up sites' calls each reach strStreamingModule_MakeHandleIndex, 14 bytes past the
    // site the other developer's patch names.
    for (c, site) in p.post_fixup_calls.iter().zip([0x46_5A39, 0x4E8_B332, 0x222_1646]) {
        assert_eq!(c.target(), 0x4D9_EDB0);
        assert_eq!(c.rva, site + 14);
    }
    // The external allocations' branch looks the record up in the external allocations' store
    // (`lea rcx, [rip + disp]` before the call) with the store's lookup, which the store's
    // resource getter (`0x140f83cb0`) calls too.
    let e = p.external_maps;
    assert_eq!(&e.code[4..7], [0x48, 0x8D, 0x0D], "lea rcx, [rip + disp]");
    assert_eq!(e.store(), 0x764_A920, "the store");
    // The record lookup the branch calls next.
    let disp = i32::from_le_bytes(e.code[12..16].try_into().unwrap());
    assert_eq!((e.branch + 16).wrapping_add_signed(disp as isize), 0xF8_3CD0);
    // The streaming allocator: its first call is the slab test, made with the map; the sweep's
    // call reaches the allocator; each of its two loops allocates a chunk through the one-chunk
    // helper, and its slab call is the one NV05 replaces, right between the two checked parts.
    let rel32 = |from: usize, code: &[u8], at: usize| {
        assert_eq!(code[at], 0xE8, "a call at {:#x}", from + at);
        let disp = i32::from_le_bytes(code[at + 1..at + 5].try_into().unwrap());
        (from + at + 5).wrapping_add_signed(disp as isize)
    };
    assert_eq!((e.allocating_call().rva, e.allocating_call().target()), (0x501_420B, 0xF_7BD0));
    assert_eq!(&e.allocator_head[0x25..0x2B], [0x48, 0x89, 0xF1, 0x4C, 0x89, 0xC3], "mov rcx, rsi; mov rbx, r8");
    assert_eq!(rel32(e.request_call, e.request_call_code, 0x2A), e.allocator);
    assert_eq!(&e.request_call_code[0x22..0x27], [0x49, 0x8D, 0x54, 0x24, 0x08], "lea rdx, [r12 + 8]");
    assert_eq!(rel32(e.allocator, e.allocator_head, 0x6D), e.chunk_alloc);
    assert_eq!(rel32(e.allocator_tail_rva(), e.allocator_tail, 0x24), e.chunk_alloc);
    assert_eq!(e.allocator + e.allocator_head.len(), s.allocate_tiny.rva);
    assert_eq!(e.allocator_tail_rva(), s.allocate_tiny.rva + 5);
    assert_eq!(rel32(e.chunk_alloc, e.chunk_alloc_code, 0x26), 0x501_4370, "the budgeted map allocation");
    // The texture dictionary store: the initializer installs the vtable whose place slot holds
    // fwTxdStore_PlaceResource, the function of the texture dictionary's host_only place call.
    let t = p.txd_store;
    assert_eq!((t.vtable(), t.store()), (0x61C_F7C0, 0xAB4_2E88));
    let place_fn = (u64::from_le_bytes(*t.place_slot) - 0x1_4000_0000) as usize;
    assert_eq!(place_fn, 0x23C_5540);
    let txd_caller = p.callers.iter().find(|c| c.call.rva == 0x23C_55C3).unwrap();
    assert_eq!(txd_caller.family, PlaceFamily::HostOnly);
    assert!(place_fn < txd_caller.call.rva && txd_caller.call.rva < place_fn + 0xA7, "the call is in the function (to 0x1423c55e7)");
}

#[test]
fn the_pager_groups_overlap_no_other_check() {
    let checks = retail().checks();
    // The group, and its checks: place_count's 30 callers, 3 fix-up calls and the external
    // allocations' branch, allocator (two parts), sweep call and one-chunk helper, the texture
    // dictionary store's initializer and place slot; title_writes' 10 sites and the Bink plane
    // setup's 5 unmap calls.
    for (group, count) in [("place_count", 30 + 3 + 5 + 2), ("title_writes", 10 + 5)] {
        let ours: Vec<&Check> = checks.iter().filter(|c| c.group == group).collect();
        assert_eq!(ours.len(), count, "{group}");
        for o in &ours {
            for c in checks.iter().filter(|c| c.rva != o.rva || c.entry != o.entry) {
                let apart = c.rva + c.expect.len() <= o.rva || o.rva + o.expect.len() <= c.rva;
                assert!(apart, "{}.{} at {:#x} overlaps {}.{} at {:#x}", o.group, o.entry, o.rva, c.group, c.entry, c.rva);
            }
        }
    }
}

/// The target of the relative branch whose displacement ends `code[..end]`, `width` bytes wide.
fn branch(site: &WriteSite, end: usize, width: usize) -> usize {
    let field = &site.code[end - width..end];
    let d = match width {
        1 => field[0] as i8 as isize,
        4 => i32::from_le_bytes(field.try_into().unwrap()) as isize,
        _ => unreachable!(),
    };
    (site.rva + end).wrapping_add_signed(d)
}

#[test]
fn the_title_write_sites_are_the_other_developers_and_the_instructions_named() {
    let w = retail().title_writes.unwrap();
    const IMAGE: usize = 0x1_4000_0000;
    let sites: Vec<usize> = w.sites().iter().map(|(_, s)| s.site() + IMAGE).collect();
    assert_eq!(sites, [
        0x1_44E4_B670,
        0x1_44FB_BEF9,
        0x1_40A1_2568,
        0x1_455C_773C,
        0x1_40F8_38BE,
        0x1_409B_2385,
        0x1_4336_1D2F,
        0x1_44E8_ABE0,
        0x1_4133_0A9C,
        0x1_4133_0AB7,
    ]);
    for (name, s) in w.sites() {
        assert!(s.len >= 5, "{name}: a call's five bytes");
        assert!(s.at + s.len <= s.code.len(), "{name}: the site inside its checked run");
        assert!(s.before <= s.len, "{name}");
        match s.resume {
            Resume::Behind => assert_ne!(s.displaced().last(), Some(&0xC3), "{name}"),
            // The epilogue whole: its ret last, nothing behind it to come back to.
            Resume::Returns => assert_eq!(s.displaced().last(), Some(&0xC3), "{name}"),
            // The jmp to the callee last; the moves before the release.
            Resume::TailCall => {
                assert_eq!(s.displaced()[s.len - 5], 0xE9, "{name}");
                assert_eq!(&s.displaced()[s.before..s.len - 5], &[0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E], "{name}: add rsp, 0x28; pop rdi; pop rsi");
            }
        }
    }
    // What each site tells, and whether before or after the instructions it moves.
    assert_eq!(w.explicit_writeback.span, Span::RcxCount);
    assert_eq!(w.entity_transform.before, 0, "rcx is the record before the moves replace it");
    assert_eq!(w.entity_z.before, 5, "told after the store");
    assert_eq!(w.entity_z.span, Span::RcxIfStored { offset: 0xC, len: 4 });
    assert_eq!(w.entity_distance.before, 8, "told after the store");
    assert_eq!(w.entity_distance.span, Span::RdxRax { offset: 0x3C, len: 2 });
    // The branches of each run land outside its site.
    let wb = w.explicit_writeback;
    assert_eq!(branch(&wb, 29, 1), wb.rva + 0x10, "the writeback loop");
    let t = w.entity_transform;
    assert_eq!(branch(&t, 23, 4), 0x4F1_4830, "Matrix34_PackTranslationInW");
    assert_eq!(branch(&t, 39, 4), 0x4FC_BA90, "fwEntityBatch_MarkInstanceBoundsDirty");
    let z = w.entity_z;
    assert_eq!(branch(&z, 37, 1), z.rva + 0xE, "the compare-exchange loop");
    assert_eq!(z.code[37], 0xC3, "its ret, which the early outs share (0x140a12573)");
    assert_eq!(z.rva + 37, 0xA1_2573);
    assert!(z.rva + 0xE < z.site());
    let d = w.entity_distance;
    assert_eq!(branch(&d, 33, 1), 0x55C_76F9, "the function's ret");
    // The glass sites: the wrapper's load then its store to the draw's field; the two epilogues.
    let gi = w.glass_initial;
    assert_eq!(gi.before, 4, "told with the wrapper in rax, before the draw can see it");
    assert_eq!(gi.span, Span::GlassVertices(Wrapper::Rax));
    assert_eq!(branch(&gi, 9, 4), 0xF8_34EA, "the vertex loop");
    let gr = w.glass_rebuild;
    assert_eq!(gr.span, Span::GlassVertices(Wrapper::ComponentOnStack(0x70)));
    assert_eq!(branch(&gr, 5, 4), 0x9B_23C0, "grcVertexBuffer_WritePackedVertex");
    assert_eq!(branch(&gr, 21, 4), 0x9B_1D60, "the vertex loop");
    let gt = w.glass_tracked;
    assert_eq!(gt.span, Span::GlassVertices(Wrapper::ComponentInRsi));
    assert_eq!(branch(&gt, 10, 1), 0x336_1CD5, "the shared exit's xmm restore");
    // Both epilogues pop the same eight registers the prologues of 0x1409b1cc0 and 0x143361680
    // push, and only they and the ret follow the stack's release.
    assert_eq!(gr.displaced()[7..], gt.displaced()[7..]);
    // The unmap: told before its first instruction, the record still in rcx; its null-resource
    // early out behind the site.
    let u = w.cpu_unmap;
    assert_eq!(u.before, 0);
    assert_eq!(branch(&u, 12, 1), u.rva + 13, "jne over the early ret");
    // The Bink plane setup's unmaps are calls of the unmap, and the span leaves out their returns.
    let Span::CpuUnmap { bink_returns } = u.span else { panic!("{:?}", u.span) };
    for (call, ret) in w.bink_plane_unmaps.iter().zip(bink_returns) {
        assert_eq!(call.target(), u.site(), "{:#x}", call.rva);
        assert_eq!(call.rva + 5, ret);
        assert!((0x442_F760..=0x442_F9D8).contains(&call.rva), "inside Bink_RegisterTexturePlanes");
    }
    // The decoders' tail calls: their callees, and the moves that hand them the stream.
    let (dm, ds) = (w.decode_multi, w.decode_single);
    assert_eq!(dm.tail_callee(dm.site()), 0x133_0CD0, "the multi-chunk decoder");
    assert_eq!(ds.tail_callee(ds.site()), 0x133_1380, "the single-chunk decoder");
    assert_eq!(dm.site() + dm.len, ds.rva, "the multi path's run ends where the single path's starts");
    for s in [dm, ds] {
        assert_eq!(s.span, Span::DecodeAdvance { cursor: 0x18 });
    }
    // No branch of a run is among the bytes its stub moves (a tail call's own jmp aside, which
    // its stub makes an absolute call).
    for (s, ends) in [
        (wb, &[29][..]),
        (t, &[23, 39]),
        (z, &[37]),
        (d, &[33]),
        (gi, &[9]),
        (gr, &[5, 21]),
        (gt, &[10]),
        (u, &[12]),
        (dm, &[]),
        (ds, &[]),
    ] {
        for &end in ends {
            assert!(end <= s.at || s.at + s.len < end, "{:#x}: a branch ending at {end} displaced", s.rva);
        }
    }
}

/// Every relative branch an executable section's bytes could hold, decoded at every byte offset
/// (so more than the code holds): `(source rva, target rva)`.
fn branches(data: &[u8], rva: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    (0..data.len()).filter_map(move |i| {
        let b = &data[i..];
        let rel8 = |n: usize| Some((*b.get(n - 1)? as i8 as isize, n));
        let rel32 = |n: usize| Some((i32::from_le_bytes(b.get(n - 4..n)?.try_into().ok()?) as isize, n));
        let (d, n) = match b {
            [0xE8 | 0xE9, ..] => rel32(5)?,
            [0x0F, 0x80..=0x8F, ..] => rel32(6)?,
            [0xEB | 0x70..=0x7F | 0xE0..=0xE3, ..] => rel8(2)?,
            _ => return None,
        };
        Some((rva + i, (rva + i + n).wrapping_add_signed(d)))
    })
}

/// The branch forms the scan finds inside the sites that are no branch: a byte in the middle of
/// another instruction, `(its rva, that instruction's rva and bytes)`. Each `0x78` reads as
/// `js rel8`, `0x7a` as `jp rel8`, `0xe0` as `loopne rel8`.
const NOT_BRANCHES: [(usize, usize, &[u8]); 5] = [
    // `sub rsp, 0x78` in grcVertexBuffer_WritePackedVertex's prologue: its immediate.
    (0x9B_23CF, 0x9B_23CC, &[0x48, 0x83, 0xEC, 0x78]),
    // `movabs rdi, 0xe0c12d7a5d4884c5` in sub_141330a50 (0x141330a70), the hash both its
    // vtable calls take: two bytes of its immediate.
    (0x133_0A76, 0x133_0A70, &[0x48, 0xBF, 0xC5, 0x84, 0x48, 0x5D, 0x7A, 0x2D, 0xC1, 0xE0]),
    (0x133_0A79, 0x133_0A70, &[0x48, 0xBF, 0xC5, 0x84, 0x48, 0x5D, 0x7A, 0x2D, 0xC1, 0xE0]),
    // `vmovaps xmm12, [rsp+0x140]` and `vmovaps xmm13, [rsp+0x150]` of the tracked build's
    // exit: their VEX prefix's second byte.
    (0x336_1D0C, 0x336_1D0B, &[0xC5, 0x78, 0x28, 0xA4, 0x24, 0x40, 0x01, 0x00, 0x00]),
    (0x336_1D15, 0x336_1D14, &[0xC5, 0x78, 0x28, 0xAC, 0x24, 0x50, 0x01, 0x00, 0x00]),
];

/// No relative branch of the retail executable lands inside a title-write site past its first
/// byte, where the call or jump over it would be cut in two: every branch form found there is a
/// byte inside one of [`NOT_BRANCHES`]. Ignored by default, so a run that did not scan is not
/// counted as a pass; `cargo test -- --ignored` runs it and fails when config.toml names no game.
#[test]
#[ignore = "scans the title's executable in config.toml's game"]
fn the_title_write_sites_are_no_branch_target_in_the_retail_executable() {
    let game = pengvin_core::paths::configured("game").expect("game in config.toml");
    let path = game.join("game_scarlett_master.exe");
    let data = std::fs::read(&path).expect("the executable");
    let image = FileImage::parse(&data).expect("a PE32+ image");
    for (from, start, bytes) in NOT_BRANCHES {
        assert_eq!(image.bytes_at(start, bytes.len()), Some(bytes), "{start:#x}");
        assert!(start < from && from < start + bytes.len(), "{from:#x} inside the instruction");
    }
    let info = &image.info;
    let sites: Vec<(&str, std::ops::Range<usize>)> = retail()
        .title_writes
        .unwrap()
        .sites()
        .iter()
        .map(|(name, s)| (*name, s.site() + 1..s.site() + s.len))
        .collect();
    const EXECUTE: u32 = 0x2000_0000;
    let mut into = Vec::new();
    let mut scanned = 0;
    for s in info.sections.iter().filter(|s| s.characteristics & EXECUTE != 0) {
        let raw = s.file_offset as usize..(s.file_offset as usize + s.file_size.min(s.virtual_size) as usize);
        for (from, to) in branches(&data[raw], s.rva as usize) {
            scanned += 1;
            if let Some((name, _)) = sites.iter().find(|(_, inside)| inside.contains(&to)) {
                into.push((from, format!("{name}: {from:#x} -> {to:#x}")));
            }
        }
    }
    assert!(scanned > 1_000_000, "the code sections scanned ({scanned} branch forms)");
    let known: Vec<usize> = NOT_BRANCHES.iter().map(|n| n.0).collect();
    let found: Vec<usize> = into.iter().map(|i| i.0).collect();
    assert_eq!(found, known, "branch forms into sites: {into:#?}");
}

#[test]
fn retail_render_phases_have_sorted_unique_ids_and_decoded_labels() {
    let hooks = retail();
    let phases = hooks.render_phases.expect("retail render phases");
    for pair in phases.names.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "phase IDs must stay strictly sorted and unique: {:?} vs {:?}",
            pair[0],
            pair[1]
        );
    }
    let required = [
        (35, "g-buffer"),
        (36, "sky and environment prepass"),
        (67, "g-buffer, opaque"),
        (78, "g-buffer, ray-tracing structures"),
    ];
    for entry in required {
        assert!(
            phases.names.contains(&entry),
            "missing decoded render phase {entry:?}"
        );
    }

    let mut image = Synthetic::of(hooks);
    let end = phases.invoke.rva + phases.invoke.entry.len();
    image.0[phases.invoke.rva..end].fill(0xFF);
    assert!(hooks.verify(&image).is_ok());

    let HookError::Mismatch(all) = phases.verify(&image).unwrap_err() else {
        panic!("a mismatch");
    };
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].group, all[0].entry.as_str(), all[0].rva),
        ("render_phases", "invoke", phases.invoke.rva)
    );
    assert_eq!(all[0].expected, phases.invoke.entry);

    image.0[phases.invoke.rva..end].copy_from_slice(phases.invoke.entry);
    assert!(phases.verify(&image).is_ok());
}
