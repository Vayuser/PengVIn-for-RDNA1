use std::cell::RefCell;
use std::rc::Rc;

use super::super::fake::{self, Memory, Said};
use super::*;

const H: u64 = streamed::HANDLE | 0x71;

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

struct Rows {
    object: usize,
    tex: usize,
    freed: Rc<RefCell<Vec<u64>>>,
}

fn rows(memory: &mut Memory, t: &At, address: u64) -> Rows {
    let object = memory.alloc(0x30);
    let drawable = memory.alloc(0x20);
    let lists = memory.alloc(0x40);
    let list = memory.alloc(16);
    let tex = memory.alloc(0x80);
    let blocks: Vec<usize> = (0..4).map(|_| memory.alloc(0x100)).collect();
    // SAFETY: the tests' title memory.
    unsafe {
        put::<u64>(object + 8, 0xA0A0);
        put::<usize>(drawable + 0x10, lists);
        put::<usize>(lists + 0x30, list);
        put::<usize>(list, tex);
        put::<u64>(tex + 0x28, 0xBEEF);
        put::<u64>(tex + 0x18, address);
        put::<u16>(tex + 0x38, 13);
        put::<u64>(t.m.globals.default_view, 0xDEFA);
    }
    fake::answer("archetype_drawable", move |_| drawable as u64);
    let mut left = blocks;
    left.reverse();
    fake::answer("alloc_aligned", move |_| left.pop().unwrap_or(0) as u64);
    let freed = Rc::new(RefCell::new(Vec::new()));
    let seen = freed.clone();
    fake::answer("free", move |a| {
        seen.borrow_mut().push(a[0]);
        0
    });
    Rows { object, tex, freed }
}

fn kept(object: usize) -> Vec<Vec<u32>> {
    // SAFETY: the object's rows as ours wrote them.
    unsafe {
        let count = get::<u32>(object + 0x24) as usize;
        let at = get::<usize>(object + 0x28);
        (0..count)
            .map(|r| {
                let e = at + 16 * r;
                let n = get::<u32>(e) as usize;
                assert_eq!(get::<u32>(e + 4) as usize, n);
                let values = get::<usize>(e + 8);
                (0..n).map(|i| get::<u32>(values + 4 * i)).collect()
            })
            .collect()
    }
}

fn setup() -> (Memory, At) {
    let mut memory = Memory::new();
    let m = fake::mips(&mut memory);
    (memory, fake::at_over(m))
}

#[test]
fn loaded_rows_are_read_from_the_memory_as_it_was_placed_up_to_the_end_value() {
    let (rows_n, words_n) = loaded::row_dimensions(13);
    assert_eq!((rows_n, words_n), (1, 8));
    let (mut memory, t) = setup();
    let r = rows(&mut memory, &t, H);
    fake::layer(|l| {
        l.kinds.insert(H, Kind::Loaded);
        l.prefixes
            .insert(H, words(&[0x1234_5678, 9, ROW_END, 2, 3, 4, 5, 6]).into());
    });
    assert_eq!(rows_from_memory_with(&t, r.object), Ok(()));
    assert_eq!(kept(r.object), [vec![0x1234_5678, 9]]);
    assert!(matches!(fake::said().as_slice(), [Said::RowPrefix(H, 32)]));
    // SAFETY: the object's room.
    assert_eq!(unsafe { get::<u32>(r.object + 0x20) }, 1);
}

#[test]
fn a_short_placement_supplies_only_its_words_before_the_end_value() {
    let (mut memory, t) = setup();
    let r = rows(&mut memory, &t, H);
    fake::layer(|l| {
        l.kinds.insert(H, Kind::Loaded);
        l.prefixes.insert(H, words(&[42, ROW_END]).into());
    });
    assert_eq!(rows_from_memory_with(&t, r.object), Ok(()));
    assert_eq!(kept(r.object), [vec![42]]);
}

#[test]
fn a_row_past_the_end_of_the_placed_memory_stops() {
    let (mut memory, t) = setup();
    let r = rows(&mut memory, &t, H);
    fake::layer(|l| {
        l.kinds.insert(H, Kind::Loaded);
        l.prefixes.insert(H, words(&[1, 2]).into());
    });
    assert_eq!(
        rows_from_memory_with(&t, r.object).map_err(|u| u.at),
        Err(0x404_D956)
    );
}

#[test]
fn a_loaded_texture_with_no_memory_kept_stops() {
    let (mut memory, t) = setup();
    let r = rows(&mut memory, &t, H);
    fake::layer(|l| l.kinds.insert(H, Kind::Loaded));
    assert_eq!(
        rows_from_memory_with(&t, r.object).map_err(|u| u.at),
        Err(0x404_D956)
    );
}

#[test]
fn a_mip_texture_at_the_rows_is_counted_and_stops() {
    let (mut memory, t) = setup();
    let r = rows(&mut memory, &t, H);
    fake::layer(|l| l.kinds.insert(H, Kind::InPlace));
    assert_eq!(
        rows_from_memory_with(&t, r.object).map_err(|u| u.at),
        Err(0x404_D956)
    );
    assert!(matches!(
        fake::said().as_slice(),
        [Said::Note(Note::MipAtReader(Reader::RowsFromMemory))]
    ));
}

#[test]
fn a_title_textures_rows_are_read_at_its_memory_and_the_old_rows_freed_first() {
    let (mut memory, t) = setup();
    let placed = memory.alloc(32);
    let r = rows(&mut memory, &t, placed as u64);
    // SAFETY: the tests' title memory: the texture's words; one old row of values.
    let old = unsafe {
        std::ptr::copy_nonoverlapping(words(&[7, 8, 9, ROW_END]).as_ptr(), placed as *mut u8, 16);
        let room = memory.alloc(16);
        let values = memory.alloc(8);
        put::<u32>(room, 1);
        put::<u32>(room + 4, 1);
        put::<usize>(room + 8, values);
        put::<u32>(r.object + 0x20, 1);
        put::<u32>(r.object + 0x24, 1);
        put::<usize>(r.object + 0x28, room);
        values as u64
    };
    assert_eq!(rows_from_memory_with(&t, r.object), Ok(()));
    assert_eq!(kept(r.object), [vec![7, 8, 9]]);
    assert_eq!(r.freed.borrow().as_slice(), [old]);
    assert!(fake::said().is_empty());
}

#[test]
fn rows_are_read_only_from_a_texture_with_memory_a_view_of_its_own_and_a_width_that_gives_a_row() {
    let (mut memory, t) = setup();
    let r = rows(&mut memory, &t, H);
    // SAFETY: the tests' title texture: the default texture's view.
    unsafe { put::<u64>(r.tex + 0x28, 0xDEFA) };
    assert_eq!(rows_from_memory_with(&t, r.object), Ok(()));
    assert!(kept(r.object).is_empty());
    // SAFETY: the tests' object.
    unsafe { put::<u64>(r.object + 8, 0) };
    fake::reset();
    assert_eq!(rows_from_memory_with(&t, r.object), Ok(()));
    assert!(fake::calls().is_empty());
}
