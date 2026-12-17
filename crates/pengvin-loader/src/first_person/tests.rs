use super::*;
use std::cell::Cell;
use std::io;

use pengvin_linux::mem::{Access, Mapping, PatchError};

fn seen(state: i32, distance: i32) -> Seen {
    Seen { state, distance, fourth: false, forced: false, phone: false, latched: false, held: false, refused: false }
}

#[test]
fn the_window_is_checked_byte_for_byte_and_its_call_goes_to_the_title_s_function() {
    assert_eq!(check_window(&WINDOW_BYTES, &PRESSED_HEAD, &NEXT_HEAD), Ok(()));
    assert_eq!(WINDOW + WINDOW_BYTES.len(), UPDATE + UPDATE_LEN, "the hash ends at the call's end");
    assert_eq!(WINDOW + CALL, 0x422_42de);
    assert_eq!((WINDOW_BYTES[CALL], WINDOW_BYTES.len() - CALL), (0xe8, 5), "the call patched is the call");
    for i in 0..WINDOW_BYTES.len() {
        let mut other = WINDOW_BYTES;
        other[i] ^= 1;
        assert!(check_window(&other, &PRESSED_HEAD, &NEXT_HEAD).is_err(), "byte {i}");
    }
    let mut short = PRESSED_HEAD;
    short[0] = 0xcc;
    assert!(check_window(&WINDOW_BYTES, &short, &NEXT_HEAD).is_err(), "the pressed-action function's head");
    let mut next = NEXT_HEAD;
    next[7] = 0;
    assert!(check_window(&WINDOW_BYTES, &PRESSED_HEAD, &next).is_err(), "the next-distance function's head");
    assert!(check_window(&WINDOW_BYTES[..10], &PRESSED_HEAD, &NEXT_HEAD).is_err(), "a short window");
}

#[test]
fn the_view_step_s_conditions_are_checked_byte_for_byte_and_their_call_goes_to_the_title_s_check() {
    assert_eq!(check_guards(&GUARDS_BYTES, &HELD_HEAD), Ok(()));
    assert_eq!(GUARDS + GUARDS_CALL, 0x422_438a, "the call to the check");
    assert_eq!(GUARDS_BYTES[GUARDS_CALL], 0xe8);
    // The conditions' last jump goes past the View step, as their others do.
    let end = GUARDS + GUARDS_BYTES.len();
    assert_eq!(end + usize::from(GUARDS_BYTES[GUARDS_BYTES.len() - 1]), 0x422_43e5);
    for i in 0..GUARDS_BYTES.len() {
        let mut other = GUARDS_BYTES;
        other[i] ^= 1;
        assert!(check_guards(&other, &HELD_HEAD).is_err(), "byte {i}");
    }
    let mut held = HELD_HEAD;
    held[2] = 0xe6;
    assert!(check_guards(&GUARDS_BYTES, &held).is_err(), "the check's head");
    assert!(check_guards(&GUARDS_BYTES[..GUARDS_CALL + 5], &HELD_HEAD).is_err(), "only the call");
}

/// An image reaching `len`, the title's offsets being where they are in it: a reservation of
/// which only the pages written are touched.
fn image(len: usize) -> Mapping {
    Mapping::anonymous(len, Access::ReadWrite).expect("an anonymous mapping")
}

/// The image's bytes.
fn bytes(image: &mut Mapping) -> &mut [u8] {
    image.as_mut_slice().expect("a readable and writable mapping")
}

#[test]
fn a_title_whose_bytes_differ_outside_the_patched_instructions_is_left_as_it_is() {
    // The update: the window, the View step's conditions and the three heads are the title's,
    // its bytes before the window are not.
    let len = NEXT + NEXT_HEAD.len();
    let mut update = image(len);
    let title = bytes(&mut update);
    title[WINDOW..][..WINDOW_BYTES.len()].copy_from_slice(&WINDOW_BYTES);
    title[GUARDS..][..GUARDS_BYTES.len()].copy_from_slice(&GUARDS_BYTES);
    title[PRESSED..][..PRESSED_HEAD.len()].copy_from_slice(&PRESSED_HEAD);
    title[NEXT..][..NEXT_HEAD.len()].copy_from_slice(&NEXT_HEAD);
    title[HELD..][..HELD_HEAD.len()].copy_from_slice(&HELD_HEAD);
    // SAFETY: an image of the test's own, which nothing runs.
    assert!(matches!(unsafe { hook_toggle(update.addr(), len) }, Ok(Patched::Differs)));
    assert_eq!(&bytes(&mut update)[WINDOW..][..WINDOW_BYTES.len()], &WINDOW_BYTES, "the call as it was");

    // The fill: its state test and the update's call are the title's, a byte before the test is not.
    let len = LIST_CALL + LIST_CALL_BYTES.len();
    let mut fill = image(len);
    let title = bytes(&mut fill);
    title[LIST..][..LIST_HEAD.len()].copy_from_slice(&LIST_HEAD);
    title[LIST_CALL..][..LIST_CALL_BYTES.len()].copy_from_slice(&LIST_CALL_BYTES);
    title[LIST] ^= 1;
    // SAFETY: as above.
    assert!(matches!(unsafe { keep_camera(fill.addr(), len) }, Ok(Patched::Differs)));
    assert_eq!(&bytes(&mut fill)[LIST + 1..][..LIST_HEAD.len() - 1], &LIST_HEAD[1..], "the test as it was");
}

#[test]
fn a_write_that_left_the_title_s_code_patched_or_writable_is_no_refusal() {
    let page = || vec![(0x1000..0x2000, libc::PROT_READ | libc::PROT_EXEC)];
    let write = |written, left| {
        let source = io::Error::from(io::ErrorKind::OutOfMemory);
        DetourError::Write(0x1000, PatchError { source, written, left })
    };
    // The error, and whether the title is as it was, the patch not in, and startup goes on.
    let cases = [
        ("refused before anything changed", write(false, Vec::new()), true),
        ("other bytes", DetourError::OtherCode(0x1000), true),
        ("no room", DetourError::NoRoom(0x1000, 0x2000), true),
        ("the bytes in, their page left writable", write(true, page()), false),
        ("nothing written, a page left writable", write(false, page()), false),
    ];
    for (name, error, as_it_was) in cases {
        match failed(error) {
            Ok(done) => assert!(as_it_was && done != Patched::Done, "{name}: {done:?}"),
            Err(left) => assert!(!as_it_was, "{name}: {left}"),
        }
    }
}

#[test]
fn fnv_is_fnv_1a_64() {
    assert_eq!(fnv(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv(b"a"), 0xaf63_dc4c_8601_ec8c);
}

#[test]
fn the_stub_passes_rsi_and_jumps_to_the_hook() {
    let code = stub(0x1122_3344_5566_7788);
    assert_eq!(code, [0x49, 0x89, 0xf1, 0x48, 0xb8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0xff, 0xe0]);
}

#[test]
fn the_list_s_fill_is_checked_byte_for_byte_and_called_by_the_update() {
    assert_eq!(check_list(&LIST_HEAD, &LIST_CALL_BYTES), Ok(()));
    let rel = i32::from_le_bytes(LIST_CALL_BYTES[4..].try_into().expect("four bytes"));
    let target = (LIST_CALL + LIST_CALL_BYTES.len()) as i64 + i64::from(rel);
    assert_eq!(target, LIST as i64, "the update's call goes to the fill");
    assert_eq!(LIST + LIST_TEST, 0xae_25b4);
    let test = &LIST_HEAD[LIST_TEST..LIST_TEST + LIST_TEST_LEN];
    assert_eq!(test, &[0x39, 0x86, 0x98, 0x00, 0x00, 0x00], "cmp [rsi+0x98], eax");
    assert_eq!(&LIST_HEAD[LIST_TEST + LIST_TEST_LEN..][..2], &[0x0f, 0x85], "then the title's jne");
    for i in 0..LIST_HEAD.len() {
        let mut other = LIST_HEAD;
        other[i] ^= 1;
        assert!(check_list(&other, &LIST_CALL_BYTES).is_err(), "byte {i}");
    }
    for i in 0..LIST_CALL_BYTES.len() {
        let mut other = LIST_CALL_BYTES;
        other[i] ^= 1;
        assert!(check_list(&LIST_HEAD, &other).is_err(), "call byte {i}");
    }
    assert!(check_list(&LIST_HEAD[..LIST_TEST], &LIST_CALL_BYTES).is_err(), "a short head");
    assert_eq!(LIST_CALL_BYTES[LIST_CALL_AT], 0xe8, "the call patched is the call");
    assert_eq!(LIST_CALL_BYTES.len() - LIST_CALL_AT, 5);
    assert_eq!(LIST_CALL + LIST_CALL_AT, 0x422_446f);
}

/// A view context as the hooks find it: 0x100 bytes with the fields at the title's own offsets,
/// written here as the title has them and not through the constants above.
struct Context([u8; 0x100]);

impl Context {
    fn new(state: i32, distance: i32) -> Self {
        let mut context = Self([0; 0x100]);
        context.put(0x98, state as u32);
        context.put(0xac, distance as u32);
        context
    }

    fn flag(mut self, at: usize) -> Self {
        self.0[at] = 1;
        self
    }

    /// The flag behind `+0x18`: `+0x10` set or not, `+0x18` pointing at `flag`.
    fn behind(mut self, set: bool, flag: *const u8) -> Self {
        self.0[0x10..0x18].copy_from_slice(&u64::from(set).to_le_bytes());
        self.0[0x18..0x20].copy_from_slice(&(flag as u64).to_le_bytes());
        self
    }

    fn put(&mut self, at: usize, value: u32) {
        self.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn get(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.0[at..at + 4].try_into().expect("four bytes"))
    }

    fn at(&mut self) -> usize {
        self.0.as_mut_ptr() as usize
    }
}

/// The title's fill for the hook: it lists what the test left for it (the count at `+0x0`, the
/// camera shown at `+0x4`, bytes the hooks never read), cameras 0x1000 up, and counts the
/// call at `+0x8`.
unsafe extern "win64" fn fill(context: usize) {
    // SAFETY: a `Context` of the test's.
    let context = unsafe { &mut *(context as *mut Context) };
    let count = context.get(0x0);
    context.put(0x84, count);
    context.put(0xf0, context.get(0x4));
    for i in 0..count {
        context.put(0x88 + 4 * i as usize, 0x1000 + i);
    }
    context.put(0x8, context.get(0x8) + 1);
}

/// The title's check of its View step for the hooks: the byte the test left at `+0xc`, one the
/// hooks never read.
unsafe extern "win64" fn check(context: usize) -> u8 {
    // SAFETY: a `Context` of the test's.
    unsafe { (*(context as *const Context)).0[0xc] }
}

/// What a flag behind `+0x18` holds.
static ON: u8 = 1;
static OFF: u8 = 0;

/// The title's functions as the hooks get them here: the test's stand-ins, handed to each call
/// (the title's own are set where the hooks go in, which no test does).
fn calls() -> Calls {
    Calls {
        pressed: pressed as *const () as usize,
        next: next_distance as *const () as usize,
        held: check as *const () as usize,
        fill: fill as *const () as usize,
    }
}

#[test]
fn the_title_s_list_gets_first_person_after_its_cameras_and_is_otherwise_left_as_it_was() {
    const ENTRY: u32 = 0xee38_e8e0;
    // The context and what the title lists (its count, its camera shown); then the count and
    // the camera shown after the hook, and whether first person's entry follows the title's.
    let cases = [
        ("on foot, the three distances", Context::new(0, 1), 3, 1, 4, 1, true),
        ("in first person: its own entry lit", Context::new(2, 1), 3, 2, 4, 3, true),
        ("two distances allowed", Context::new(0, 0), 2, 0, 3, 0, true),
        ("one distance, in first person", Context::new(2, 0), 1, 0, 2, 1, true),
        ("the title's fourth offered: full", Context::new(0, 3).flag(0xd9), 4, 0, 4, 0, false),
        ("full, in first person", Context::new(2, 2), 4, 2, 4, 2, false),
        ("nothing listed", Context::new(0, 1), 0, 0, 0, 0, false),
        ("nothing listed, in first person", Context::new(2, 1), 0, 0, 0, 0, false),
        ("a view forced", Context::new(0, 1).flag(0xd0), 3, 1, 3, 1, false),
        ("a phone request", Context::new(2, 1).flag(0xd6), 3, 1, 3, 1, false),
        ("the phone up", Context::new(2, 1).flag(0xd7), 3, 1, 3, 1, false),
        ("the phone up, its other flag", Context::new(0, 1).flag(0xed), 3, 1, 3, 1, false),
        ("another state", Context::new(1, 1), 3, 1, 3, 1, false),
        ("the title refuses its toggle", Context::new(0, 1).flag(0xd3), 3, 1, 3, 1, false),
        ("its other refusal", Context::new(0, 1).flag(0xde), 3, 1, 3, 1, false),
        ("a refusal in first person, which the toggle leaves", Context::new(2, 1).flag(0xde), 3, 2, 4, 3, true),
        ("View's step held by the title's check: its one camera", Context::new(0, 1).flag(0xc), 1, 0, 1, 0, false),
        ("View's step held by +0xe0, in first person", Context::new(2, 1).flag(0xe0), 3, 1, 3, 1, false),
    ];
    for (name, mut context, count, shown, count_after, shown_after, listed) in cases {
        let state = context.get(0x98);
        context.put(0x0, count);
        context.put(0x4, shown);
        // SAFETY: a context of the title's size; `fill` and `check` stand for the title's.
        unsafe { fill_list_with(calls(), context.at()) };
        assert_eq!(context.get(0x8), 1, "{name}: the title's fill, called once");
        assert_eq!((context.get(0x84), context.get(0xf0)), (count_after, shown_after), "{name}");
        let cameras: Vec<u32> = (0..4).map(|i| context.get(0x88 + 4 * i)).collect();
        let mut want: Vec<u32> = (0..count).map(|i| 0x1000 + i).collect();
        if listed {
            want.push(ENTRY);
        }
        want.resize(4, 0);
        assert_eq!(cameras, want, "{name}: the cameras");
        assert_eq!(context.get(0x98), state, "{name}: the state, which follows the fourth camera");
    }
}

#[test]
fn the_fill_s_state_test_becomes_a_test_of_every_bit_but_first_person_s() {
    // `test dword [rsi+0x98], 0xfffffffd; ret`: the zero flag, on which the title's jne goes
    // on to fill the list, in the states 0 and 2 only.
    assert_eq!(list_stub(), [0xf7, 0x86, 0x98, 0x00, 0x00, 0x00, 0xfd, 0xff, 0xff, 0xff, 0xc3]);
}

/// The title's answer with `down` the actions pressed; how often asked, and whether the context
/// was read (its fields or the flag behind `+0x18`, clear).
fn ask(action: u32, down: &[u32], seen_now: Seen, next_is: i32) -> (bool, Option<Step>, usize, bool) {
    let asks = Cell::new(0);
    let looked = Cell::new(false);
    let (yes, step) = answer(
        action,
        |a| {
            asks.set(asks.get() + 1);
            down.contains(&a)
        },
        || {
            looked.set(true);
            seen_now
        },
        || {
            looked.set(true);
            false
        },
        |_| next_is,
    );
    (yes, step.and_then(|(_, _, s)| s), asks.get(), looked.get())
}

#[test]
fn the_title_s_answer_is_asked_first_and_kept() {
    // Its toggle pressed: yes, and nothing else asked or read.
    assert_eq!(ask(TOGGLE, &[TOGGLE], seen(NORMAL, 0), 1), (true, None, 1, false));
    // Another action of the title's through the same function: its own answer.
    assert_eq!(ask(VIEW[0], &[VIEW[0]], seen(NORMAL, 2), 3), (true, None, 1, false));
    assert_eq!(ask(0x1234, &[VIEW[0]], seen(NORMAL, 2), 3), (false, None, 1, false));
    // No View: no, and the context is not read.
    assert_eq!(ask(TOGGLE, &[], seen(NORMAL, 2), 3), (false, None, 3, false));
}

#[test]
fn view_goes_to_first_person_after_the_farthest_distance_and_back() {
    for view in VIEW {
        assert!(!ask(TOGGLE, &[view], seen(NORMAL, 0), 1).0);
        assert!(!ask(TOGGLE, &[view], seen(NORMAL, 1), 2).0);
        assert!(!ask(TOGGLE, &[view], seen(NORMAL, 2), 0).0, "the title steps on within the three");
        assert_eq!(ask(TOGGLE, &[view], seen(NORMAL, 2), 3).1, Some(Step::Enter));
        assert_eq!(ask(TOGGLE, &[view], seen(FIRST_PERSON, 2), 3).1, Some(Step::Leave));
        // First person reached at any distance is left the same way.
        assert_eq!(ask(TOGGLE, &[view], seen(FIRST_PERSON, 0), 1).1, Some(Step::Leave));
    }
}

#[test]
fn the_fourth_distance_keeps_its_place() {
    // At 1 with distance 2 off, the title's next is 3: first person.
    assert_eq!(step(seen(NORMAL, 1), || false, || 3), Some(Step::Enter));
    // On the fourth distance: the title's own step, back to the first.
    let fourth = Seen { fourth: true, ..seen(NORMAL, 3) };
    assert_eq!(step(fourth, || false, || panic!("not asked")), None);
    // The fourth on at one of the three, as the title also has it: its own step too.
    assert_eq!(step(Seen { fourth: true, ..seen(NORMAL, 0) }, || false, || panic!("not asked")), None);
    assert_eq!(step(seen(NORMAL, 3), || false, || panic!("not asked")), None);
    // The other override is the title's.
    assert_eq!(step(seen(1, 2), || false, || panic!("not asked")), None);
}

/// The flag behind `+0x18`, where it must stay unread.
fn unread() -> bool {
    panic!("the flag behind +0x18 read")
}

#[test]
fn nothing_is_asked_where_an_earlier_condition_holds_and_the_flag_behind_0x18_is_asked_last() {
    for state in [NORMAL, FIRST_PERSON] {
        let at = seen(state, 2);
        let earlier = [
            ("the phone up", Seen { phone: true, ..at }),
            ("the title's latch", Seen { latched: true, ..at }),
            ("the title's check or +0xe0", Seen { held: true, ..at }),
            ("a view forced", Seen { forced: true, ..at }),
        ];
        for (name, seen) in earlier {
            assert_eq!(step(seen, unread, || 3), None, "{name}");
        }
        assert_eq!(step(at, || true, || 3), None, "the flag set");
        assert!(step(at, || false, || 3).is_some(), "the flag clear");
    }
    // The camera menu: only for a list the entry would go in, in the normal state or first
    // person, and past the rest of View's conditions.
    let listing = [
        ("nothing listed", seen(NORMAL, 1), 0),
        ("the list full", seen(FIRST_PERSON, 1), 4),
        ("the phone up", Seen { phone: true, ..seen(FIRST_PERSON, 1) }, 3),
        ("another state", seen(1, 1), 3),
        ("the toggle refused", Seen { refused: true, ..seen(NORMAL, 1) }, 3),
        ("the title's check or +0xe0", Seen { held: true, ..seen(FIRST_PERSON, 1) }, 3),
        ("a view forced", Seen { forced: true, ..seen(NORMAL, 1) }, 3),
    ];
    for (name, seen, count) in listing {
        assert_eq!(with_first_person(seen, count, 0, unread), None, "{name}");
    }
    assert_eq!(with_first_person(seen(NORMAL, 1), 3, 1, || true), None, "the flag set");
    assert_eq!(with_first_person(seen(NORMAL, 1), 3, 1, || false), Some((4, 1)), "the flag clear");
}

#[test]
fn a_view_press_says_which_view_what_it_saw_and_what_it_asked() {
    let phone = Seen { phone: true, ..seen(FIRST_PERSON, 2) };
    for view in VIEW {
        // Nothing asked: still no, with the press for the log.
        assert_eq!(answer(TOGGLE, |a| a == view, || phone, unread, |_| 3), (false, Some((view, phone, None))));
        assert_eq!(
            answer(TOGGLE, |a| a == view, || seen(NORMAL, 0), || false, |_| 1),
            (false, Some((view, seen(NORMAL, 0), None)))
        );
    }
    assert_eq!(
        answer(TOGGLE, |a| a == VIEW[1], || seen(FIRST_PERSON, 2), || false, |_| 3),
        (true, Some((VIEW[1], seen(FIRST_PERSON, 2), Some(Step::Leave))))
    );
    // No View: nothing read, nothing to say.
    assert_eq!(answer(TOGGLE, |_| false, || panic!("not read"), unread, |_| 3), (false, None));
}

/// The title's "pressed this update": `count` actions at `events`.
unsafe extern "win64" fn pressed(count: u32, events: *const usize, action: u32) -> u8 {
    if count > 1 {
        return 0; // Not a list of the test's: nothing to read.
    }
    // SAFETY: the test's list.
    let down = unsafe { std::slice::from_raw_parts(events, count as usize) };
    u8::from(down.contains(&(action as usize)))
}

/// The title's next distance: the one after `from`.
unsafe extern "win64" fn next_distance(_context: usize, from: i32) -> i32 {
    from + 1
}

#[test]
fn the_hook_reads_the_context_at_the_title_s_offsets_and_asks_the_title_s_own_functions() {
    let view = [VIEW[0] as usize];
    let toggle = [TOGGLE as usize];
    // The context, the actions pressed, the toggle's answer.
    let cases = [
        ("at the farthest distance: into first person", Context::new(0, 2), &view[..], 1),
        ("at a nearer distance: the title's own step", Context::new(0, 0), &view[..], 0),
        ("in first person: out of it", Context::new(2, 0), &view[..], 1),
        ("the title's fourth distance on", Context::new(0, 2).flag(0xd9), &view[..], 0),
        ("a view forced", Context::new(0, 2).flag(0xd0), &view[..], 0),
        ("a phone request", Context::new(2, 2).flag(0xd6), &view[..], 0),
        ("the phone up", Context::new(2, 2).flag(0xd7), &view[..], 0),
        ("the phone up, its other flag", Context::new(2, 2).flag(0xed), &view[..], 0),
        ("View's step held by the title's check", Context::new(0, 2).flag(0xc), &view[..], 0),
        ("held by the title's check, in first person", Context::new(2, 0).flag(0xc), &view[..], 0),
        ("held by +0xe0", Context::new(0, 2).flag(0xe0), &view[..], 0),
        ("held by +0xe0, in first person", Context::new(2, 0).flag(0xe0), &view[..], 0),
        ("held by the flag behind +0x18", Context::new(0, 2).behind(true, &ON), &view[..], 0),
        ("held by it, in first person", Context::new(2, 0).behind(true, &ON), &view[..], 0),
        ("the flag behind +0x18 clear", Context::new(0, 2).behind(true, &OFF), &view[..], 1),
        ("+0x18 without +0x10: no flag", Context::new(0, 2).behind(false, &ON), &view[..], 1),
        ("the title's toggle itself", Context::new(0, 0), &toggle[..], 1),
        ("the title's toggle with View's step held", Context::new(0, 2).flag(0xe0), &toggle[..], 1),
        ("nothing pressed", Context::new(2, 2), &[][..], 0),
    ];
    for (name, mut context, down, want) in cases {
        // SAFETY: the title's arguments as the stub hands them on (the actions pressed, the
        // context being updated), and the test's stand-ins for its functions.
        let answer = unsafe { toggle_pressed_with(calls(), down.len() as u32, down.as_ptr(), TOGGLE, context.at()) };
        assert_eq!(answer, want, "{name}");
    }
}

#[test]
fn nothing_is_read_through_0x18_where_the_title_would_not_read_it() {
    // `+0x10` set and `+0x18` at a page that faults when read: each case stops before the flag,
    // where the title stops before it too.
    let unreadable = Mapping::anonymous(1, Access::None).expect("an anonymous mapping");
    let poisoned = |context: Context| context.behind(true, unreadable.addr() as *const u8);
    let view = [VIEW[0] as usize];
    // A View press, and what stops it before the flag.
    let presses = [
        ("the title's latch", Context::new(0, 2).flag(0xe9)),
        ("the title's check", Context::new(0, 2).flag(0xc)),
        ("a view forced", Context::new(2, 0).flag(0xd0)),
        ("+0xe0", Context::new(2, 0).flag(0xe0)),
        ("the phone up", Context::new(0, 2).flag(0xd7)),
    ];
    for (name, context) in presses {
        let mut context = poisoned(context);
        // SAFETY: the title's arguments as the stub hands them on, the test's stand-ins.
        let answer = unsafe { toggle_pressed_with(calls(), 1, view.as_ptr(), TOGGLE, context.at()) };
        assert_eq!(answer, 0, "{name}");
    }
    // A fill, what the title lists, and what keeps first person's entry out before the flag.
    let fills = [
        ("nothing listed", Context::new(0, 1), 0),
        ("the list full", Context::new(2, 2), 4),
        ("another state", Context::new(1, 1), 3),
        ("the phone up", Context::new(2, 1).flag(0xed), 3),
        ("the toggle refused", Context::new(0, 1).flag(0xd3), 3),
        ("the title's check", Context::new(0, 1).flag(0xc), 1),
        ("a view forced", Context::new(0, 1).flag(0xd0), 3),
        ("+0xe0", Context::new(2, 1).flag(0xe0), 3),
    ];
    for (name, context, count) in fills {
        let mut context = poisoned(context);
        context.put(0x0, count);
        // SAFETY: a context of the title's size, the test's stand-ins.
        unsafe { fill_list_with(calls(), context.at()) };
        assert_eq!(context.get(0x84), count, "{name}: the title's list");
    }
}

#[test]
fn each_press_that_asks_nothing_is_logged_once_and_only_the_first_few() {
    let mut logged = Vec::new();
    let at = |distance| (VIEW[0], seen(NORMAL, distance));
    assert!(first_time(&mut logged, at(0)));
    assert!(!first_time(&mut logged, at(0)), "the same press again");
    assert!(first_time(&mut logged, (VIEW[1], seen(NORMAL, 0))), "the other View");
    assert!(first_time(&mut logged, (VIEW[0], Seen { phone: true, ..seen(NORMAL, 0) })), "another context");
    for distance in 1..PROBED as i32 - 2 {
        assert!(first_time(&mut logged, at(distance)));
    }
    assert_eq!(logged.len(), PROBED);
    assert!(!first_time(&mut logged, at(100)), "no room left");
}
