use super::super::fake::{self, Memory, Said, Try, plain};
use super::*;

const H: u64 = streamed::HANDLE | 0x41;

struct Scene {
    _memory: Memory,
    t: At,
    texture: usize,
    item: usize,
    block: usize,
    context: usize,
}

fn scene() -> Scene {
    let mut memory = Memory::new();
    let m = fake::mips(&mut memory);
    let t = fake::at_over(m);
    let texture = memory.alloc(0x80);
    let item = memory.alloc(0x60);
    let item_vtable = memory.alloc(8);
    let layout = memory.alloc(72);
    let layout_vtable = memory.alloc(32);
    let block = memory.alloc(0x12B0);
    let context = memory.alloc(0x121B0);
    // SAFETY: the tests' title memory.
    unsafe {
        put::<u64>(texture + 0x18, H);
        put::<usize>(item, item_vtable);
        put::<usize>(item_vtable, fake::texel_fn());
        put::<u16>(item + 8, 2);
        put::<u16>(item + 0xA, 2);
        put::<u8>(item + 0xE, 1);
        put::<u8>(item + 0xF, 28);
        put::<usize>(item + 0x38, layout);
        put::<usize>(layout, layout_vtable);
        put::<usize>(layout_vtable + 24, t.m.calls.linear_offset);
        put::<u32>(layout + 48, 4);
        put::<u32>(layout + 32, 8);
        put::<u32>(layout + 36, 16);
        put::<u8>(block + 8, 1);
        put::<usize>(block + 0x12A8, context);
    }
    fake::set_tls_block(Some(block));
    fake::answer("dict_ready", |_| 1);
    fake::answer("texture_by_hash", move |_| texture as u64);
    fake::answer("readback_item", move |_| item as u64);
    fake::answer("texel", |a| {
        let (item, out, x, y) = (a[0] as usize, a[1] as usize, a[2] as usize, a[3] as usize);
        // SAFETY: the item and the 16 bytes ours handed the stand-in.
        unsafe {
            let image = get::<usize>(item + 0x18);
            put::<[u8; 4]>(out, get::<[u8; 4]>(image + 8 * y + 4 * x));
            put::<u32>(out + 4, x as u32);
            put::<u32>(out + 8, y as u32);
        }
        0
    });
    locked(&t.state.cpu_read).insert(H);
    fake::layer(|l| l.kinds.insert(H, Kind::InPlace));
    Scene {
        _memory: memory,
        t,
        texture,
        item,
        block,
        context,
    }
}

fn shown(first: u32) {
    fake::layer(|l| l.shown.insert(H, first));
}

fn level0(answer: Try) {
    fake::layer(|l| l.tries.insert((H, 0), answer));
}

fn done(t: &At) -> u8 {
    // SAFETY: the title's done flag.
    unsafe { get::<u8>(t.m.globals.readback_done) }
}

fn table(t: &At, index: usize) -> ([u8; 4], u32, u32) {
    // SAFETY: the title's table.
    unsafe {
        let e = t.m.globals.readback_table + 16 * index;
        (get(e), get(e + 4), get(e + 8))
    }
}

#[test]
fn the_cpu_reader_reads_level_0_into_the_titles_table_once() {
    let s = scene();
    shown(0);
    level0(Try::Ready(plain(2, 2, 4, 1)));
    // SAFETY: the tests' block.
    unsafe { put::<u8>(s.block + 8, 0) };
    readback_once_with(&s.t).expect("transcribed");
    assert_eq!(done(&s.t), 1);
    assert_eq!(table(&s.t, 0), ([1, 2, 3, 4], 0, 0));
    assert_eq!(table(&s.t, 1), ([9, 10, 11, 12], 0, 1));
    assert_eq!(table(&s.t, 2), ([5, 6, 7, 8], 1, 0));
    assert_eq!(table(&s.t, 3), ([13, 14, 15, 16], 1, 1));
    // SAFETY: the item, the context and the title's globals.
    unsafe {
        assert_eq!(get::<u8>(s.item + 0x4A), 1);
        assert_eq!(get::<u8>(s.context + 0x121A4), 1);
        assert_eq!(get::<u64>(s.t.m.globals.readback_item), 0);
        assert_eq!(get::<u64>(s.t.m.globals.readback_texture), s.texture as u64);
    }
    assert_eq!(fake::calls_of("readback_item"), [vec![s.texture as u64]]);
    assert_eq!(fake::calls_of("tls_init").len(), 2);
    assert_eq!(fake::calls_of("item_free_dest"), [vec![s.item as u64]]);
    assert_eq!(fake::calls_of("item_free"), [vec![s.item as u64]]);
    assert!(matches!(fake::said().as_slice(), [Said::TryLevel(H, 0, 0)]));
    fake::reset();
    readback_once_with(&s.t).expect("transcribed");
    assert!(fake::calls().is_empty());
}

#[test]
fn until_level_0_can_be_read_without_waiting_the_reader_returns_and_is_asked_again() {
    let s = scene();
    readback_once_with(&s.t).expect("transcribed");
    shown(1);
    readback_once_with(&s.t).expect("transcribed");
    assert!(fake::said().is_empty());
    shown(0);
    level0(Try::NotYet);
    readback_once_with(&s.t).expect("transcribed");
    assert!(matches!(fake::said().as_slice(), [Said::TryLevel(H, 0, 0)]));
    assert_eq!(done(&s.t), 0);
    assert!(fake::calls_of("readback_item").is_empty());
    assert_eq!(s.t.state.no_image.load(Ordering::Relaxed), 3);
    level0(Try::Ready(plain(2, 2, 4, 1)));
    readback_once_with(&s.t).expect("transcribed");
    assert_eq!(done(&s.t), 1);
}

#[test]
fn a_refused_level_0_is_said_and_asked_again() {
    let s = scene();
    shown(0);
    level0(Try::Dead);
    readback_once_with(&s.t).expect("transcribed");
    assert_eq!(done(&s.t), 0);
    assert!(fake::calls_of("readback_item").is_empty());
    assert_eq!(s.t.state.no_image.load(Ordering::Relaxed), 0);
}

#[test]
fn a_texture_not_there_or_whose_memory_is_no_handle_is_not_read() {
    let s = scene();
    fake::answer("texture_by_hash", |_| 0);
    readback_once_with(&s.t).expect("transcribed");
    // SAFETY: the tests' title texture.
    unsafe { put::<u64>(s.texture + 0x18, 0x7000_0000) };
    let texture = s.texture;
    fake::answer("texture_by_hash", move |_| texture as u64);
    readback_once_with(&s.t).expect("transcribed");
    assert!(fake::said().is_empty());
    assert_eq!(done(&s.t), 0);
    fake::answer("dict_ready", |_| 0);
    fake::reset();
    readback_once_with(&s.t).expect("transcribed");
    assert_eq!(fake::names(), ["dict_ready"]);
}

#[test]
fn a_handle_not_handed_out_for_the_reader_or_naming_nothing_live_is_counted() {
    let s = scene();
    locked(&s.t.state.cpu_read).clear();
    readback_once_with(&s.t).expect("transcribed");
    assert!(
        matches!(
            fake::said()[..],
            [Said::Note(Note::NotForReader(Reader::ReadbackOnce))]
        ),
        "{:?}",
        fake::said()
    );
    fake::layer(|l| l.kinds.remove(&H));
    fake::reset();
    readback_once_with(&s.t).expect("transcribed");
    assert!(matches!(
        fake::said()[..],
        [Said::Note(Note::StaleAtReader(Reader::ReadbackOnce))]
    ));
    assert_eq!(done(&s.t), 0);
}

#[test]
fn an_item_that_does_not_fit_level_0_leaves_the_table_empty_and_finishes() {
    let s = scene();
    shown(0);
    level0(Try::Ready(plain(4, 4, 4, 1)));
    readback_once_with(&s.t).expect("transcribed");
    assert_eq!(done(&s.t), 1);
    assert_eq!(table(&s.t, 0), ([0; 4], 0, 0));
    assert!(fake::calls_of("texel").is_empty());
    assert_eq!(fake::calls_of("item_free"), [vec![s.item as u64]]);
}

#[test]
fn a_block_format_item_reads_level_0_in_rows_of_blocks() {
    let s = scene();
    // SAFETY: the tests' item.
    unsafe {
        put::<u16>(s.item + 8, 8);
        put::<u16>(s.item + 0xA, 4);
        put::<u8>(s.item + 0xF, 71);
    }
    fake::answer("bits_per_element", |_| 4);
    let mut image = plain(8, 4, 2, 1);
    image.layout.row_pitch = 16;
    image.layout.rows = 1;
    image.bytes.truncate(16);
    shown(0);
    level0(Try::Ready(image));
    fake::answer("texel", |a| {
        if (a[2], a[3]) == (0, 0) {
            // SAFETY: the item's image and the 16 bytes ours handed the stand-in.
            unsafe {
                put::<[u8; 4]>(
                    a[1] as usize,
                    get::<[u8; 4]>(get::<usize>(a[0] as usize + 0x18)),
                )
            };
        }
        0
    });
    readback_once_with(&s.t).expect("transcribed");
    assert_eq!(done(&s.t), 1);
    assert_eq!(fake::calls_of("bits_per_element"), [vec![71]]);
    assert_eq!(fake::calls_of("texel").len(), 32);
    assert_eq!(table(&s.t, 0), ([1, 2, 3, 4], 0, 0));
}

#[test]
fn a_thread_with_no_block_of_the_titles_tls_stops_the_reader_where_the_title_reads_it() {
    let s = scene();
    shown(0);
    level0(Try::Ready(plain(2, 2, 4, 1)));
    fake::set_tls_block(None);
    assert_eq!(
        readback_once_with(&s.t).map_err(|u| u.at),
        Err(0x12_38EB),
        "the block tested before the item is used"
    );
    assert!(fake::calls_of("tls_init").is_empty());
    assert_eq!(done(&s.t), 0);
}
