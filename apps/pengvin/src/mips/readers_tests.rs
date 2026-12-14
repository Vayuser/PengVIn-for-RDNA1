use std::cell::RefCell;
use std::rc::Rc;

use super::super::fake::{self, Memory, Said, plain};
use super::*;

const H: u64 = streamed::HANDLE | 0x61;

fn setup() -> (Memory, At) {
    let mut memory = Memory::new();
    let m = fake::mips(&mut memory);
    let t = fake::at_over(m);
    fake::answer("bits_per_element", |_| 32);
    fake::answer("row_pitch", |_| 8);
    fake::answer("slice_pitch", |_| 16);
    fake::answer("level_extent", |_| 2);
    fake::answer("level_depth", |_| 1);
    (memory, t)
}

fn texture(memory: &mut Memory, address: u64) -> usize {
    let tex = memory.alloc(0x80);
    // SAFETY: the tests' title memory.
    unsafe {
        put::<u16>(tex + 0xE, 0x88);
        put::<u64>(tex + 0x18, address);
        put::<u16>(tex + 0x38, 2);
        put::<u16>(tex + 0x3A, 2);
        put::<u16>(tex + 0x3C, 1);
        put::<u8>(tex + 0x3E, 1);
        put::<u8>(tex + 0x3F, 28);
        put::<u8>(tex + 0x42, 1);
    }
    tex
}

fn loaded(handle: u64) {
    fake::layer(|l| l.kinds.insert(handle, Kind::Loaded));
}

fn title_layout(memory: &mut Memory, t: &At, entry: usize) -> usize {
    let layout = memory.alloc(72);
    // SAFETY: the tests' title memory.
    unsafe {
        put::<u32>(layout + 20, 0);
        put::<u32>(layout + 32, 8);
        put::<u32>(layout + 40, 2);
        put::<usize>(t.m.globals.view_layouts + 8 * entry, layout);
    }
    layout
}

fn global_texture(t: &At, index: usize, texture: usize) {
    let pengvin_game::hooks::ViewTexture::Global(at) = t.m.fills[index].texture else {
        panic!("fill {index} finds its texture by a getter");
    };
    // SAFETY: the tests' title global.
    unsafe { put::<usize>(at, texture) };
}

fn view(t: &At, index: usize) -> (u64, u64, usize) {
    let view = t.m.fills[index].view;
    // SAFETY: the tests' title view.
    unsafe { (get(view + 8), get(view + 16), get(view + 24)) }
}

#[test]
fn a_fill_of_a_loaded_texture_gives_its_view_the_level_laid_out_by_a_layout_of_ours() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, H);
    loaded(H);
    let image = plain(2, 2, 4, 1);
    fake::layer(|l| l.levels.insert((H, 0), image.clone()));
    let title = title_layout(&mut memory, &t, 0);
    global_texture(&t, 0, tex);
    assert_eq!(fill(&t, 0), Ok(()));
    let (texels, size, layout) = view(&t, 0);
    assert_eq!(size, 2 << 32 | 2);
    assert_ne!(layout, title, "a layout of the group's");
    // SAFETY: the group's layout object and the image it kept.
    unsafe {
        let l = &*(layout as *const PlainLayout);
        assert_eq!((l.level, l.row, l.rows, l.size), (0, 8, 2, 16));
        let laid = std::slice::from_raw_parts(texels as *const u8, 16);
        assert_eq!(laid, image.bytes.as_slice());
    }
    assert!(matches!(fake::said().as_slice(), [Said::Level(H, 0, 0)]));
    assert_eq!(locked(&t.state.view_images).len(), 1);
}

#[test]
fn a_fill_of_a_title_texture_gives_the_titles_layout_and_memory() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, 0x7000_0000);
    let resource = fake::object(&mut memory, 0x58, fake::resource_address_fn());
    // SAFETY: the tests' title texture.
    unsafe { put::<usize>(tex + 0x20, resource) };
    fake::answer("resource_address", |_| 0x7000_0000);
    fake::answer("cpu_address_of", |_| 0x7100_0000);
    let title = title_layout(&mut memory, &t, 2);
    global_texture(&t, 2, tex);
    assert_eq!(fill(&t, 2), Ok(()));
    assert_eq!(view(&t, 2), (0x7100_0000, 2 << 32 | 2, title));
    assert_eq!(
        fake::calls_of("cpu_address_of"),
        [vec![0x7000_0000, resource as u64]]
    );
    assert!(fake::said().is_empty());
}

#[test]
fn a_filled_view_or_one_with_no_texture_is_left_alone() {
    let (mut memory, t) = setup();
    assert_eq!(fill(&t, 0), Ok(()));
    assert_eq!(view(&t, 0), (0, 0, 0));
    let tex = texture(&mut memory, 0x7000_0000);
    global_texture(&t, 0, tex);
    // SAFETY: the tests' title view.
    unsafe { put::<u64>(t.m.fills[0].view + 8, 0x55) };
    fake::reset();
    assert_eq!(fill(&t, 0), Ok(()));
    assert_eq!(view(&t, 0), (0x55, 0, 0));
    assert!(fake::calls().is_empty());
}

#[test]
fn the_thrice_getter_tests_then_takes_its_texture_and_the_one_whose_swizzle_picks_the_layout() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, 0x7000_0000);
    let other = texture(&mut memory, 0x7000_0000);
    // SAFETY: the tests' title texture: swizzle mode 9.
    unsafe { put::<u8>(other + 0x40, 9) };
    let answers = Rc::new(RefCell::new(vec![other, tex, 1]));
    let next = answers.clone();
    fake::answer("getter", move |_| {
        next.borrow_mut().pop().unwrap_or(0) as u64
    });
    let title = title_layout(&mut memory, &t, 1 + 10);
    fake::answer("cpu_address_of", |a| a[0]);
    assert_eq!(fill(&t, 1), Ok(()));
    assert_eq!(fake::calls_of("getter").len(), 3);
    assert_eq!(view(&t, 1), (0x7000_0000, 2 << 32 | 2, title));
}

#[test]
fn a_fill_by_height_takes_its_entry_and_height_for_a_texture_that_high() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, 0x7000_0000);
    // SAFETY: 2112 rows.
    unsafe { put::<u16>(tex + 0x3A, 2112) };
    fake::answer("getter", move |_| tex as u64);
    fake::answer("cpu_address_of", |a| a[0]);
    let at = title_layout(&mut memory, &t, 0);
    let otherwise = title_layout(&mut memory, &t, 5);
    assert_eq!(fill(&t, 5), Ok(()));
    assert_eq!(view(&t, 5), (0x7000_0000, 2112 << 32 | 2, at));
    // SAFETY: the tests' title view and texture.
    unsafe {
        put::<u64>(t.m.fills[5].view + 8, 0);
        put::<u16>(tex + 0x3A, 2);
    }
    assert_eq!(fill(&t, 5), Ok(()));
    assert_eq!(view(&t, 5), (0x7000_0000, 2 << 32 | 2, otherwise));
}

#[test]
fn a_fill_of_a_mip_handle_is_counted_and_stops() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, H);
    fake::layer(|l| l.kinds.insert(H, Kind::InPlace));
    global_texture(&t, 4, tex);
    let rva = t.m.fills[4].function.rva as u64;
    assert_eq!(fill(&t, 4).map_err(|u| u.at), Err(rva));
    assert!(matches!(
        fake::said().as_slice(),
        [Said::Note(Note::MipAtReader(Reader::Fill))]
    ));
    assert_eq!(view(&t, 4), (0, 0, 0));
}

#[test]
fn a_fill_whose_level_is_refused_stops_at_the_fill() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, H);
    loaded(H);
    title_layout(&mut memory, &t, 6);
    global_texture(&t, 6, tex);
    let rva = t.m.fills[6].function.rva as u64;
    assert_eq!(fill(&t, 6).map_err(|u| u.at), Err(rva));
    assert_eq!(view(&t, 6), (0, 0, 0));
}

#[test]
fn a_fill_with_no_title_layout_reads_level_0_by_its_own() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, H);
    loaded(H);
    fake::layer(|l| l.levels.insert((H, 0), plain(2, 2, 4, 9)));
    global_texture(&t, 0, tex);
    assert_eq!(fill(&t, 0), Ok(()));
    let (texels, _, layout) = view(&t, 0);
    assert_ne!(texels, 0);
    // SAFETY: the group's layout object.
    assert_eq!(unsafe { (*(layout as *const PlainLayout)).level }, 0);
}

#[test]
fn the_ramp_samples_a_loaded_textures_level_0_kept_from_its_first_sample() {
    let (mut memory, t) = setup();
    loaded(H);
    let image = plain(2, 2, 4, 3);
    fake::layer(|l| l.levels.insert((H, 0), image.clone()));
    let first = ramp_address_with(&t, H, 0).expect("sampled");
    assert_ne!(first, 0);
    // SAFETY: the ramp's image, 16 bytes.
    let laid = unsafe { std::slice::from_raw_parts(first as *const u8, 16) };
    assert_eq!(laid, image.bytes.as_slice());
    assert_eq!(fake::calls_of("row_pitch"), [vec![2, RAMP_FORMAT, 0]]);
    let resource = fake::object(&mut memory, 0x58, fake::resource_address_fn());
    fake::answer("resource_address", |_| H);
    assert_eq!(ramp_address_with(&t, 0, resource as u64), Ok(first));
    let reads = fake::said()
        .into_iter()
        .filter(|s| matches!(s, Said::CachedLevel0))
        .count();
    assert_eq!(reads, 1);
}

#[test]
fn the_ramp_samples_a_promoted_loaded_textures_handle_not_its_objects_memory() {
    let (mut memory, t) = setup();
    loaded(H);
    let image = plain(2, 2, 4, 5);
    fake::layer(|l| l.levels.insert((H, 0), image.clone()));
    let resource = fake::object(&mut memory, 0x58, fake::resource_address_fn());
    fake::answer("resource_address", |_| 0x7000_0000);
    let at = ramp_address_with(&t, H, resource as u64).expect("sampled");
    assert_ne!(at, 0);
    // SAFETY: the ramp's image, 16 bytes.
    let laid = unsafe { std::slice::from_raw_parts(at as *const u8, 16) };
    assert_eq!(laid, image.bytes.as_slice());
    assert!(fake::calls_of("cpu_address_of").is_empty());
}

#[test]
fn the_ramps_image_outlives_a_release_until_the_sampling_threads_next_sample() {
    let (_memory, t) = setup();
    let other = H + 1;
    loaded(H);
    loaded(other);
    let image = plain(2, 2, 4, 3);
    fake::layer(|l| {
        l.levels.insert((H, 0), image.clone());
        l.levels.insert((other, 0), plain(2, 2, 4, 0x40));
    });
    let at = ramp_address_with(&t, H, 0).expect("sampled");
    let kept = Arc::downgrade(locked(&t.state.ramp).get(&H).expect("kept by handle"));
    locked(&t.state.ramp).remove(&H);
    assert!(kept.upgrade().is_some(), "the sampling thread still holds it");
    // SAFETY: the ramp's image, 16 bytes, still held.
    let laid = unsafe { std::slice::from_raw_parts(at as *const u8, 16) };
    assert_eq!(laid, image.bytes.as_slice());
    ramp_address_with(&t, other, 0).expect("sampled");
    assert!(kept.upgrade().is_none(), "gone once no sample can read it");
}

#[test]
fn the_ramp_skips_a_sample_of_a_texture_with_no_level_0() {
    let (_memory, t) = setup();
    loaded(H);
    assert_eq!(ramp_address_with(&t, H, 0), Ok(0));
    assert!(locked(&t.state.ramp).is_empty());
}

#[test]
fn the_ramp_reads_a_texture_with_no_handle_at_its_memory() {
    let (_memory, t) = setup();
    fake::answer("cpu_address_of", |_| 0x7100_0000);
    assert_eq!(ramp_address_with(&t, 0x7000_0000, 0), Ok(0x7100_0000));
    assert_eq!(fake::calls_of("cpu_address_of"), [vec![0x7000_0000, 0]]);
    assert!(fake::said().is_empty());
}

#[test]
fn the_ramp_at_a_mip_handle_is_counted_and_stops() {
    let (_memory, t) = setup();
    fake::layer(|l| l.kinds.insert(H, Kind::Whole));
    assert_eq!(
        ramp_address_with(&t, H, 0).map_err(|u| u.at),
        Err(0x77_A75D)
    );
    assert!(matches!(
        fake::said().as_slice(),
        [Said::Note(Note::MipAtReader(Reader::Ramp))]
    ));
}

fn item(memory: &mut Memory, t: &At, level: u32, size: u64) -> usize {
    let item = memory.alloc(0x60);
    let layout = memory.alloc(72);
    // SAFETY: the tests' title memory.
    unsafe {
        put::<usize>(layout, t.m.globals.layout_vtable);
        put::<usize>(t.m.globals.layout_vtable + 56, fake::layout_plain_size_fn());
        put::<u32>(layout + 32, 8);
        put::<u32>(layout + 36, 16);
        put::<u32>(layout + 40, 2);
        put::<u32>(layout + 44, 1);
        put::<usize>(item + 0x38, layout);
        put::<u32>(item + 0x40, level);
    }
    fake::answer("layout_plain_size", move |_| size);
    item
}

fn new16(memory: &mut Memory, sizes: &[usize]) -> Vec<usize> {
    let blocks: Vec<usize> = sizes.iter().map(|&s| memory.alloc(s)).collect();
    let mut left = blocks.clone();
    left.reverse();
    fake::answer("new16", move |_| left.pop().unwrap_or(0) as u64);
    blocks
}

fn block_texture(memory: &mut Memory, address: u64) -> usize {
    let tex = texture(memory, address);
    // SAFETY: the tests' title texture.
    unsafe { put::<u8>(tex + 0x3F, 71) };
    tex
}

#[test]
fn the_winds_level_0_of_a_loaded_texture_is_the_layers_level_in_the_titles_item() {
    let (mut memory, t) = setup();
    let tex = block_texture(&mut memory, H);
    loaded(H);
    let image = plain(2, 2, 4, 5);
    fake::layer(|l| l.levels.insert((H, 0), image.clone()));
    let item = item(&mut memory, &t, 0, 16);
    fake::answer("readback_sync_level", move |_| item as u64);
    let blocks = new16(&mut memory, &[0x4508, 16]);
    let cache = bc_level0_with(&t, tex).expect("made") as usize;
    assert_eq!(cache, blocks[0]);
    assert_eq!(
        fake::calls_of("readback_sync_level"),
        [vec![tex as u64, 0, 0]],
        "no copy out"
    );
    assert_eq!(fake::calls_of("item_free_source"), [vec![item as u64]]);
    // SAFETY: the cache, the item and its image.
    unsafe {
        assert_eq!(get::<usize>(cache), item);
        assert_eq!(get::<[u8; 4]>(cache + 0x4008), [0xFF; 4]);
        assert_eq!(get::<u8>(cache + 0x4008 + 0x3FF), 0xFF);
        assert_eq!(get::<u8>(cache + 0x4408), 0);
        assert_eq!(get::<usize>(item + 0x18), blocks[1]);
        assert_eq!(get::<u32>(item + 0x24), 16);
        assert_eq!((get::<u8>(item + 0x4A), get::<u8>(item + 0x49)), (1, 1));
        let laid = std::slice::from_raw_parts(blocks[1] as *const u8, 16);
        assert_eq!(laid, image.bytes.as_slice());
    }
}

fn level_reads() -> Vec<(u64, u32, u32)> {
    fake::said()
        .into_iter()
        .filter_map(|s| match s {
            Said::Level(h, level, slice) => Some((h, level, slice)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_six_slice_textures_item_gets_each_slice_its_layout_lays_out_in_order() {
    let scene = |depth: u32, slice: u32| {
        let (mut memory, t) = setup();
        let tex = block_texture(&mut memory, H);
        // SAFETY: the tests' title texture: six slices of a cube.
        unsafe {
            put::<u16>(tex + 0x3C, 6);
            put::<u8>(tex + 0x3E, 2);
        }
        loaded(H);
        fake::layer(|l| {
            for s in 0..6 {
                l.slices.insert((H, 0, s), plain(2, 2, 4, 0x10 * s as u8));
            }
        });
        let item = item(&mut memory, &t, 0, 16 * u64::from(depth));
        // SAFETY: the item's slice and its layout's depth.
        unsafe {
            put::<u32>(item + 0x44, slice);
            put::<u32>(get::<usize>(item + 0x38) + 44, depth);
        }
        fake::answer("readback_sync_level", move |_| item as u64);
        let blocks = new16(&mut memory, &[0x4508, 16 * depth as usize]);
        bc_level0_with(&t, tex).expect("made");
        // SAFETY: the item's image, `depth` slices of 16 bytes.
        let laid = unsafe { std::slice::from_raw_parts(blocks[1] as *const u8, 16 * depth as usize) }
            .to_vec();
        (laid, level_reads())
    };
    let (laid, reads) = scene(6, 0);
    assert_eq!(
        reads,
        (0..6).map(|s| (H, 0, s)).collect::<Vec<_>>(),
        "each slice of the level"
    );
    let every: Vec<u8> = (0..6u32)
        .flat_map(|s| plain(2, 2, 4, 0x10 * s as u8).bytes)
        .collect();
    assert_eq!(laid, every, "slices in order at the layout's slice pitch");
    fake::clear();
    let (laid, reads) = scene(1, 2);
    assert_eq!(reads, [(H, 0, 2)]);
    assert_eq!(laid, plain(2, 2, 4, 0x20).bytes);
}

#[test]
fn the_winds_level_0_of_a_title_texture_is_copied_out_by_the_title() {
    let (mut memory, t) = setup();
    let tex = block_texture(&mut memory, 0x7000_0000);
    fake::answer("readback_sync_level", |_| 0x4444);
    let blocks = new16(&mut memory, &[0x4508]);
    assert_eq!(bc_level0_with(&t, tex), Ok(blocks[0] as u64));
    assert_eq!(
        fake::calls_of("readback_sync_level"),
        [vec![tex as u64, 0, 1]]
    );
    // SAFETY: the cache.
    assert_eq!(unsafe { get::<u64>(blocks[0]) }, 0x4444);
    assert!(fake::said().is_empty());
}

#[test]
fn the_winds_level_0_stops_at_a_texture_of_no_block_format() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, 0x7000_0000);
    new16(&mut memory, &[0x4508]);
    assert_eq!(bc_level0_with(&t, tex).map_err(|u| u.at), Err(0x56E_1A3C));
}

#[test]
fn a_loaded_item_with_a_refused_level_or_a_layout_not_the_titles_stops_the_reader() {
    let (mut memory, t) = setup();
    let tex = block_texture(&mut memory, H);
    loaded(H);
    let item = item(&mut memory, &t, 0, 16);
    fake::answer("readback_sync_level", move |_| item as u64);
    new16(&mut memory, &[0x4508, 16]);
    assert_eq!(bc_level0_with(&t, tex).map_err(|u| u.at), Err(0x56E_19AE));
    fake::layer(|l| l.levels.insert((H, 0), plain(2, 2, 4, 5)));
    // SAFETY: the item's layout object.
    unsafe { put::<usize>(get::<usize>(item + 0x38), 0x99) };
    new16(&mut memory, &[0x4508, 16]);
    assert_eq!(bc_level0_with(&t, tex).map_err(|u| u.at), Err(0x56E_19AE));
}

#[test]
fn the_winds_level_0_of_a_mip_handle_is_counted_and_stops() {
    let (mut memory, t) = setup();
    let tex = block_texture(&mut memory, H);
    fake::layer(|l| l.kinds.insert(H, Kind::InPlace));
    new16(&mut memory, &[0x4508]);
    assert_eq!(bc_level0_with(&t, tex).map_err(|u| u.at), Err(0x56E_19AE));
    assert!(matches!(
        fake::said().as_slice(),
        [Said::Note(Note::MipAtReader(Reader::BcLevel0))]
    ));
    assert!(fake::calls_of("readback_sync_level").is_empty());
}

fn wind_entry(memory: &mut Memory, texture: usize, capacity: u32) -> usize {
    let e = memory.alloc(0x100);
    let items = memory.alloc(8 * 4);
    // SAFETY: the tests' title memory.
    unsafe {
        put::<usize>(e + 0xD0, texture);
        put::<u8>(e + 0xB9, 1);
        put::<u32>(e + 0xD8, capacity);
        put::<usize>(e + 0xE0, items);
    }
    e
}

#[test]
fn the_winds_levels_of_a_loaded_texture_are_the_layers_levels_in_the_titles_items() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, H);
    // SAFETY: two levels.
    unsafe { put::<u8>(tex + 0x42, 2) };
    loaded(H);
    fake::layer(|l| {
        l.levels.insert((H, 0), plain(2, 2, 4, 0x10));
        l.levels.insert((H, 1), plain(2, 2, 4, 0x20));
    });
    let items = [item(&mut memory, &t, 0, 16), item(&mut memory, &t, 1, 16)];
    fake::answer("readback_sync_level", move |a| items[a[1] as usize] as u64);
    let blocks = new16(&mut memory, &[0x1010, 16, 0x1010, 16]);
    let e = wind_entry(&mut memory, tex, 4);
    // SAFETY: the entry's items array.
    let array = unsafe { get::<u64>(e + 0xE0) };
    assert_eq!(wind_levels_with(&t, e), Ok(array));
    assert!(fake::calls_of("array_reserve").is_empty());
    assert_eq!(
        fake::calls_of("readback_sync_level"),
        [vec![tex as u64, 0, 0], vec![tex as u64, 1, 0]]
    );
    let levels: Vec<_> = fake::said()
        .into_iter()
        .filter_map(|s| match s {
            Said::Level(h, level, slice) => Some((h, level, slice)),
            _ => None,
        })
        .collect();
    assert_eq!(levels, [(H, 0, 0), (H, 1, 0)]);
    // SAFETY: the entry, its caches and items.
    unsafe {
        assert_eq!(get::<u32>(e + 0xDC), 2);
        for (level, (cache, image)) in [(blocks[0], blocks[1]), (blocks[2], blocks[3])]
            .into_iter()
            .enumerate()
        {
            assert_eq!(get::<usize>(array as usize + 8 * level), cache);
            assert_eq!(get::<usize>(cache + 0x1008), items[level]);
            assert_eq!(get::<u32>(cache + 0x1000), 0x100);
            assert_eq!(get::<u32>(cache + 0xFF0), u32::MAX);
            assert_eq!(get::<u64>(cache + 0xFF4), 0xDEAD_BEEF_DEAD_BEEF);
            assert_eq!(get::<usize>(items[level] + 0x18), image);
            assert_eq!(get::<u8>(image), 0x10 * (level as u8 + 1));
        }
    }
}

#[test]
fn the_winds_levels_of_a_title_texture_are_the_titles_and_a_short_array_is_reserved() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, 0x7000_0000);
    // SAFETY: three levels.
    unsafe { put::<u8>(tex + 0x42, 3) };
    fake::answer("readback_sync_level", |a| 0x4400 + a[1]);
    let blocks = new16(&mut memory, &[0x1010, 0x1010, 0x1010]);
    let e = wind_entry(&mut memory, tex, 1);
    assert!(wind_levels_with(&t, e).is_ok());
    assert_eq!(
        fake::calls_of("array_reserve"),
        [vec![(e + 0xD8) as u64, 3]]
    );
    assert_eq!(
        fake::calls_of("readback_sync_level"),
        [
            vec![tex as u64, 0, 0],
            vec![tex as u64, 1, 0],
            vec![tex as u64, 2, 0]
        ]
    );
    assert!(fake::said().is_empty());
    // SAFETY: the third cache.
    assert_eq!(unsafe { get::<u64>(blocks[2] + 0x1008) }, 0x4402);
}

#[test]
fn the_winds_levels_once_made_or_of_no_texture_are_left() {
    let (mut memory, t) = setup();
    let e = wind_entry(&mut memory, 0, 4);
    assert_eq!(wind_levels_with(&t, e), Ok(0));
    let tex = texture(&mut memory, 0x7000_0000);
    let e = wind_entry(&mut memory, tex, 4);
    // SAFETY: the entry has its levels.
    unsafe { put::<u32>(e + 0xDC, 1) };
    assert_eq!(wind_levels_with(&t, e), Ok(tex as u64));
    assert!(fake::calls().is_empty());
}

#[test]
fn the_winds_levels_of_a_mip_handle_are_counted_and_stop() {
    let (mut memory, t) = setup();
    let tex = texture(&mut memory, H);
    fake::layer(|l| l.kinds.insert(H, Kind::InPlace));
    let e = wind_entry(&mut memory, tex, 4);
    assert_eq!(wind_levels_with(&t, e).map_err(|u| u.at), Err(0x97_83AA));
    assert!(matches!(
        fake::said().as_slice(),
        [Said::Note(Note::MipAtReader(Reader::WindLevels))]
    ));
    assert!(fake::calls_of("readback_sync_level").is_empty());
}
