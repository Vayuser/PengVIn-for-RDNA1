//! First person as the View button's fourth step, and an entry of the camera menu's own
//! (`title.first_person`). View's step is larp-villain's (48d3a71, see THIRD-PARTY.md); the camera
//! menu's part is new here.
//!
//! What the title does (retail build, image offsets): its view context (vtable +0x65b7d70) is
//! updated once a frame by +0x42240e0 (the vtable's slot 5, its only reference), on the title's
//! own thread, with the context in `rsi` from its seventh instruction on. That update asks
//! +0x14c9a0 (`count`, `events`, `action`: the action among this update's pressed actions, a
//! plain scan) for the first-person toggle (0x5596a781, the call at +0x42242de) and for View
//! (0xbd4a4d8d, else 0xb36375c2). With either, and the context's latch `+0xe9` clear, it notes
//! the press (`+0xdf`, `+0xf4`), then:
//! - toggle, state `+0x98` 0: unless `+0xd3`, `+0xde` or a phone request (`+0xd6` without
//!   `+0xa8`), its setter +0x5711080 to 2, first person;
//! - toggle, state not 0: the setter to 0, then (the setting `+0xe8`, from the global
//!   +0xa945103, 1 from the title's start) +0x5710fc0 with the view saved for the kind of vehicle
//!   (+0x6de5d0: `+0xbc` + 4 x kind; 1 to 3 the distances 0 to 2, 0 first person) puts that view
//!   back;
//! - View, state 0 (checked after the toggle) and nothing holding the step (+0x4224387 to
//!   +0x42243c8: the check +0x6de550, which reads `+0xe6`, `+0xdb` and `+0xdc`; a view forced,
//!   `+0xd0`; `+0xe0`; the flag behind `+0x18`, where it and `+0x10` are set): the next distance
//!   (+0x42245c0 with +0x4224870), which runs over four: the three (`+0xac` 0 to 2, each while
//!   its setting allows) and a fourth, `+0xac` 3 with `+0xd9` 1, only while +0xae2840 allows it
//!   (a flag of the player's, `+0x131` bit 1); else back to the first.
//!
//! In first person View does nothing but note the press. No input tried is bound to the toggle
//! (larp-villain's finding); +0x36ca390 makes an object of its own for it (vtable +0x6490f40).
//!
//! The call at +0x42242de goes to [`toggle_pressed`] (`r9` = `rsi`, the context): the title's
//! answer first, always; when that is no, View is pressed in the same update, no phone is up
//! (`+0xd7`, `+0xed`, `+0xd6`), the latch is clear (with it set the title takes no press) and
//! nothing holds View's step (the four conditions above, the title's check asked; between the
//! call and them the update writes only `+0xdf` and `+0xf4`, and what it calls only reads, so they
//! read here as they will there), the answer is yes
//! - in first person (state 2): the title leaves it its own way, and the same press then takes
//!   its next distance from the view put back;
//! - in the normal state at the end of the distances: when the title's own next step
//!   (+0x4224870 from `+0xac`, `+0xd9` clear) would be 3 or more, that is the fourth distance or
//!   back to the first. The title then goes into first person its own way (or does not, for its
//!   own reasons, and steps as before); in first person its cycle does not step.
//!
//! Of those conditions the flag behind `+0x18` is asked last, as the title asks it: only where the
//! latch and the other three let the press get to it. So nothing is read through `+0x18` where
//! the title would not read it in the same update.
//!
//! So: 0, 1, 2, first person, then (the fourth distance where the title allows it,) 0. Nothing
//! of the context is written here; the title's conditions and bookkeeping are all its own.
//!
//! The camera menu (D-pad down held): its CAMERA entry is the View action 0xbd4a4d8d (vtable
//! +0x6490500), and choosing it presses View. The entry reads a list of the context's that
//! +0xae2580 fills in the update (called at +0x422446f with the context, on the updates that
//! get there: +0x4224439 to +0x4224452 skip it on two globals and a call): the camera shown
//! `+0xf0`, the count `+0x84`, the cameras `+0x88` (the fourth distance, then the three, each
//! where the title allows it). Its label
//! (+0x36ca450, the class's slot 71) and its check (+0x36ca710, slot 74) need two or more. The
//! list is filled only in the normal state (+0xae25b4: `cmp [rsi+0x98], eax`, eax 0, else out):
//! in first person it is empty and CAMERA greyed out. So that compare becomes a call to
//! [`list_stub`], which asks the same of the normal state and of first person (`test dword
//! [rsi+0x98], !2`; any other state still leaves the list empty). In first person the title then
//! lists what the normal state would, CAMERA is usable, and choosing it leaves first person by the
//! hook. Nothing else reads the list: of the functions that get the context (+0x5073c20,
//! +0x5047900) only those two read `+0x84` or `+0xf0`. It goes in only with the hook: without it
//! View does nothing in first person.
//!
//! First person is also an entry of the list's own, so the menu reads "1 / 2 / 3 / 4" with 4 lit
//! in first person: the update's call to the fill (+0x422446f) goes to [`fill_list`], which calls
//! the fill and then, where the list has room, puts first person's camera (0xee38e8e0, the one
//! +0x4224710 asks for in first person) after the title's cameras, and in first person shows it.
//! The label numbers the entries by their place, lights the one shown (`+0xf0` below the count,
//! its camera not 0) and has its text for two, three and four entries; the list holds four (the
//! state `+0x98` follows it). Not where the title listed nothing, the phone is up or something
//! holds View's step: View asks nothing there either (where the title's check holds it and
//! +0x6de570 does not, the title lists one camera of its own, which leaves CAMERA greyed out;
//! first person's entry would make it two). Nor in the normal state while the title refuses its
//! toggle (`+0xd3`, `+0xde`), where View cannot reach first person. Where the title offers its
//! own fourth (some vehicles' seats, `+0xd9`, first in the list) the list is full: first person
//! has no entry there. The flag behind `+0x18` is read last here too, only for a list the entry
//! would go in, in the normal state or first person: past its state test (+0xae25c0) the title's
//! fill, just returned, has read it itself (and listed nothing where it is set).
//!
//! Not done, from the title's code and not seen in play: where something holds View's step (a
//! view forced, the title's check, `+0xe0`, the flag behind `+0x18`) View asks nothing, in first
//! person too, and the list stays the title's: first person entered before stays until View may
//! step again, unless the title leaves it itself. larp-villain has since let View ask for the
//! toggle with a view forced (1f2b6f5).
//!
//! The log says what the hook saw: each step it asks, with the View action pressed; a View press
//! that asks nothing, once per View and context seen, the first few, with the context's flags;
//! and the first few changes of the view state the toggle's query sees.
//!
//! Before anything is written: the update's bytes from its start to the end of the call (a hash,
//! and the call's window as bytes; the context is in `rsi` only so), the call's target, the View
//! step's conditions as bytes and their call's target, and the first bytes of the three functions
//! of the title the hook calls; for the menu, the fill's bytes from its start to the end of its
//! state test and the update's call to it. Other bytes: left alone, said so. A write that fails
//! after its bytes went in, or that leaves the title's pages writable, is an error of
//! [`apply_asked`]'s, which startup stops on.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicI64, AtomicU8, AtomicUsize};

use pengvin_probe::Mutex;

use crate::detour::DetourError;
use crate::frame_rate::Patched;

/// The view context's update (image offset), and its bytes from there to the end of the hooked
/// call: their length and FNV-1a 64 hash.
const UPDATE: usize = 0x422_40e0;
const UPDATE_LEN: usize = 0x203;
const UPDATE_HASH: u64 = 0xb5b1_3a60_09fe_439d;

/// The window around the call, from `mov rcx, rsi` of the call before it to the call itself
/// (image offset, bytes), and the call's offset in it.
const WINDOW: usize = 0x422_42b4;
const CALL: usize = 0x2a;
const WINDOW_BYTES: [u8; 0x2f] = [
    0x48, 0x89, 0xf1, // mov rcx, rsi
    0x48, 0x89, 0xfa, // mov rdx, rdi
    0xe8, 0x81, 0x53, 0xe9, 0xfd, // call +0x20b9640
    0x48, 0x8b, 0x05, 0x52, 0xfb, 0x78, 0x06, // mov rax, [+0xa9b3e18]: the actions
    0x41, 0xb8, 0x81, 0xa7, 0x96, 0x55, // mov r8d, 0x5596a781: the toggle
    0x8b, 0xb8, 0x94, 0x0e, 0x00, 0x00, // mov edi, [rax+0xe94]: count
    0x48, 0x8b, 0x98, 0x98, 0x0e, 0x00, 0x00, // mov rbx, [rax+0xe98]: events
    0x89, 0xf9, // mov ecx, edi
    0x48, 0x89, 0xda, // mov rdx, rbx
    0xe8, 0xbd, 0x86, 0xf2, 0xfb, // call +0x14c9a0
];

/// The title's "pressed this update" (the call's target) and its first bytes.
const PRESSED: usize = 0x14_c9a0;
const PRESSED_HEAD: [u8; 8] = [0x85, 0xc9, 0x74, 0x27, 0x89, 0xc8, 0x45, 0x31];
/// The title's next camera distance (context, from) and its first bytes.
const NEXT: usize = 0x422_4870;
const NEXT_HEAD: [u8; 8] = [0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83];

/// The conditions of the title's View step, after the toggle's (image offset, bytes): its check
/// (the call), the forced view, `+0xe0` and the flag behind `+0x18`, each of which holds the step;
/// and the call's offset in them.
const GUARDS: usize = 0x422_4387;
const GUARDS_CALL: usize = 3;
const GUARDS_BYTES: [u8; 0x41] = [
    0x48, 0x89, 0xf1, // mov rcx, rsi
    0xe8, 0xc1, 0xa1, 0x4b, 0xfc, // call +0x6de550: its check
    0x84, 0xc0, // test al, al
    0x75, 0x52, // jne +0x42243e5: no step
    0x80, 0xbe, 0xd0, 0x00, 0x00, 0x00, 0x00, // cmp byte [rsi+0xd0], 0: a view forced
    0x75, 0x49, // jne: no step
    0x80, 0xbe, 0xe0, 0x00, 0x00, 0x00, 0x00, // cmp byte [rsi+0xe0], 0
    0x75, 0x40, // jne: no step
    0x48, 0x83, 0x7e, 0x10, 0x00, // cmp qword [rsi+0x10], 0
    0x48, 0x8b, 0x46, 0x18, // mov rax, [rsi+0x18]
    0x0f, 0x95, 0xc1, // setne cl
    0x48, 0x85, 0xc0, // test rax, rax
    0x0f, 0x95, 0xc2, // setne dl
    0x20, 0xca, // and dl, cl
    0x80, 0xfa, 0x01, // cmp dl, 1
    0x75, 0x04, // jne: no flag
    0x8a, 0x00, // mov al, [rax]: the flag behind +0x18
    0xeb, 0x02, // jmp
    0x31, 0xc0, // xor eax, eax
    0x84, 0xc0, // test al, al
    0x75, 0x1d, // jne: no step
];
/// The title's check that holds its View step (context; not 0: held) and its first bytes.
const HELD: usize = 0x6d_e550;
const HELD_HEAD: [u8; 8] = [0x80, 0xb9, 0xdc, 0x00, 0x00, 0x00, 0x01, 0x75];

/// The camera menu's list: the function that fills it (image offset) and its bytes from there to
/// the end of its state test.
const LIST: usize = 0xae_2580;
const LIST_HEAD: [u8; 0x40] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, // push r15, r14, rsi, rdi, rbp, rbx
    0x48, 0x83, 0xec, 0x28, // sub rsp, 0x28
    0x40, 0x8a, 0xa9, 0xd9, 0x00, 0x00, 0x00, // mov bpl, [rcx+0xd9]: fourth distance on
    0x44, 0x8b, 0xb1, 0xac, 0x00, 0x00, 0x00, // mov r14d, [rcx+0xac]: distance
    0x48, 0x89, 0xce, // mov rsi, rcx: the context
    0x31, 0xc0, // xor eax, eax
    0x40, 0x84, 0xed, // test bpl, bpl
    0x44, 0x89, 0xf1, // mov ecx, r14d
    0x0f, 0x45, 0xc8, // cmovne ecx, eax
    0x89, 0x8e, 0xf0, 0x00, 0x00, 0x00, // mov [rsi+0xf0], ecx: the camera shown
    0x89, 0x86, 0x84, 0x00, 0x00, 0x00, // mov [rsi+0x84], eax: no cameras
    0x39, 0x86, 0x98, 0x00, 0x00, 0x00, // cmp [rsi+0x98], eax: the normal state?
    0x0f, 0x85, 0x30, 0x01, 0x00, 0x00, // jne +0xae26f0: else out, the list empty
];
/// The state test in it: its offset and length.
const LIST_TEST: usize = 0x34;
const LIST_TEST_LEN: usize = 6;
/// The update's call to the fill, with the context (image offset, bytes).
const LIST_CALL: usize = 0x422_446c;
const LIST_CALL_BYTES: [u8; 8] = [
    0x48, 0x89, 0xf1, // mov rcx, rsi
    0xe8, 0x0c, 0xe1, 0x8b, 0xfc, // call +0xae2580
];
/// The call in it.
const LIST_CALL_AT: usize = 3;

/// The list's fields: the camera shown, the count, the cameras (u32 each), and how many cameras
/// it holds.
const SHOWN: usize = 0xf0;
const COUNT: usize = 0x84;
const CAMERAS: usize = 0x88;
const LIST_SLOTS: u32 = 4;
/// First person's entry: the camera the title shows in first person.
const FIRST_PERSON_CAMERA: u32 = 0xee38_e8e0;

/// The actions: the first-person toggle and View's two.
const TOGGLE: u32 = 0x5596_a781;
const VIEW: [u32; 2] = [0xbd4a_4d8d, 0xb363_75c2];

/// The context's fields read: state (i32), distance (i32), fourth distance on (u8), forced view
/// (u8), phone request (u8), phone up (u8 each), the latch (u8), the toggle's refusals (u8 each),
/// and two more conditions of the View step: a flag (u8), and a flag behind a pointer (`+0x18`,
/// read where it and `+0x10` are not 0).
const STATE: usize = 0x98;
const DISTANCE: usize = 0xac;
const FOURTH: usize = 0xd9;
const FORCED: usize = 0xd0;
const REQUEST: usize = 0xd6;
const PHONE: [usize; 2] = [0xd7, 0xed];
const LATCH: usize = 0xe9;
const REFUSALS: [usize; 2] = [0xd3, 0xde];
const HOLD: usize = 0xe0;
const HOLD_SET: usize = 0x10;
const HOLD_BEHIND: usize = 0x18;

const NORMAL: i32 = 0;
const FIRST_PERSON: i32 = 2;
/// The fourth distance's `+0xac`: a step to it or past it ends the three.
const PAST_THREE: i32 = 3;

/// FNV-1a, 64 bits.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

/// Why the title's bytes are not the ones expected, if not: the call's window (whose call must go
/// to `PRESSED`) and the heads of the two functions called.
fn check_window(window: &[u8], pressed: &[u8], next: &[u8]) -> Result<(), &'static str> {
    if window != WINDOW_BYTES {
        return Err("the call's window");
    }
    let rel = i32::from_le_bytes([window[CALL + 1], window[CALL + 2], window[CALL + 3], window[CALL + 4]]);
    if (WINDOW + CALL + 5) as i64 + i64::from(rel) != PRESSED as i64 {
        return Err("the call's target");
    }
    if pressed != PRESSED_HEAD {
        return Err("the pressed-action function");
    }
    if next != NEXT_HEAD {
        return Err("the next-distance function");
    }
    Ok(())
}

/// Why the View step's conditions are not the ones expected, if not: their bytes (whose call must
/// go to `HELD`) and the head of the title's check.
fn check_guards(guards: &[u8], held: &[u8]) -> Result<(), &'static str> {
    if guards != GUARDS_BYTES {
        return Err("the View step's conditions");
    }
    let rel = i32::from_le_bytes(guards[GUARDS_CALL + 1..GUARDS_CALL + 5].try_into().expect("four bytes"));
    if (GUARDS + GUARDS_CALL + 5) as i64 + i64::from(rel) != HELD as i64 {
        return Err("the View step's call to its check");
    }
    if held != HELD_HEAD {
        return Err("the View step's check");
    }
    Ok(())
}

/// Why the fill's bytes are not the ones expected, if not: its head and the update's call to it.
fn check_list(head: &[u8], call: &[u8]) -> Result<(), &'static str> {
    if head != LIST_HEAD {
        return Err("the list's fill");
    }
    if call != LIST_CALL_BYTES {
        return Err("the update's call to the fill");
    }
    Ok(())
}

/// The code the fill's state test calls in its place: the zero flag set in the normal state and
/// in first person (the title's, in the normal state only), every register kept.
fn list_stub() -> [u8; 11] {
    let mut code = [0u8; 11];
    code[..2].copy_from_slice(&[0xf7, 0x86]); // test dword [rsi+STATE], !FIRST_PERSON
    code[2..6].copy_from_slice(&(STATE as u32).to_le_bytes());
    code[6..10].copy_from_slice(&(!(FIRST_PERSON as u32)).to_le_bytes());
    code[10] = 0xc3; // ret
    code
}

/// The code the toggle's call goes to: the context to the fourth argument, then on to `hook`.
fn stub(hook: usize) -> [u8; 15] {
    let mut code = [0u8; 15];
    code[..3].copy_from_slice(&[0x49, 0x89, 0xf1]); // mov r9, rsi
    code[3..5].copy_from_slice(&[0x48, 0xb8]); // mov rax, hook
    code[5..13].copy_from_slice(&(hook as u64).to_le_bytes());
    code[13..].copy_from_slice(&[0xff, 0xe0]); // jmp rax
    code
}

/// What the hook asks of the title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Its toggle: into first person.
    Enter,
    /// Its toggle: out of it.
    Leave,
}

/// The view context as a View press finds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    state: i32,
    distance: i32,
    fourth: bool,
    forced: bool,
    phone: bool,
    /// The title's latch: it takes no press while set.
    latched: bool,
    /// Two of the View step's other conditions hold it: the title's check, `+0xe0`. The last, the
    /// flag behind `+0x18`, is read apart, only where the title reads it.
    held: bool,
    /// The title refuses its toggle into first person (`+0xd3`, `+0xde`).
    refused: bool,
}

/// What a View press asks of the toggle; `flag`, whether the flag behind `+0x18` holds View's
/// step, asked last, as the title asks it: where its latch and its View step's other conditions
/// let it get there; `next`, the title's next distance from `seen.distance`, only asked in the
/// normal state at a distance. Nothing where the title would not step View.
fn step(seen: Seen, flag: impl FnOnce() -> bool, next: impl FnOnce() -> i32) -> Option<Step> {
    if seen.phone || seen.latched || seen.held || seen.forced || flag() {
        return None;
    }
    match seen.state {
        FIRST_PERSON => Some(Step::Leave),
        NORMAL if !seen.fourth && (0..PAST_THREE).contains(&seen.distance) && next() >= PAST_THREE => {
            Some(Step::Enter)
        }
        _ => None,
    }
}

/// The camera menu's list with first person as an entry of its own: from the context and the
/// title's count and camera shown, the count and the camera shown with it (first person's entry
/// at the title's count), or none where the list stays the title's: where View would not reach
/// first person or leave it. `flag` (as [`step`]'s) is asked last, only for a list the entry
/// would go in, in the normal state or first person: there the title's fill has just read it.
fn with_first_person(seen: Seen, count: u32, shown: u32, flag: impl FnOnce() -> bool) -> Option<(u32, u32)> {
    if count == 0 || count >= LIST_SLOTS || seen.phone {
        return None;
    }
    let listed = match seen.state {
        NORMAL if !seen.refused => (count + 1, shown),
        FIRST_PERSON => (count + 1, count),
        _ => return None,
    };
    if seen.held || seen.forced || flag() {
        return None;
    }
    Some(listed)
}

/// What the toggle's query answers, and what a View press saw and asked (none: no View pressed).
type Answer = (bool, Option<(u32, Seen, Option<Step>)>);

/// The toggle's answer: the title's own (`pressed`, always asked first), else whether View asks
/// for it; `seen`, `flag` and `next` are only asked then, the last two as [`step`] asks them.
/// With View pressed, also which View, the context seen and the step asked (none: the title's
/// own way).
fn answer(
    action: u32,
    pressed: impl Fn(u32) -> bool,
    seen: impl FnOnce() -> Seen,
    flag: impl FnOnce() -> bool,
    next: impl FnOnce(i32) -> i32,
) -> Answer {
    if pressed(action) {
        return (true, None);
    }
    if action != TOGGLE {
        return (false, None);
    }
    let Some(view) = VIEW.into_iter().find(|&v| pressed(v)) else {
        return (false, None);
    };
    let seen = seen();
    let asked = step(seen, flag, || next(seen.distance));
    (asked.is_some(), Some((view, seen, asked)))
}

/// How many View presses that ask nothing are logged, each View and context seen once.
const PROBED: usize = 8;
/// How many changes of the view state the toggle's query sees are logged.
const PROBED_STATES: usize = 16;

/// Whether `press` is to be logged: not logged before, and room left.
fn first_time(logged: &mut Vec<(u32, Seen)>, press: (u32, Seen)) -> bool {
    if logged.len() >= PROBED || logged.contains(&press) {
        return false;
    }
    logged.push(press);
    true
}

/// The View presses that asked nothing, logged so far.
static UNASKED: Mutex<Vec<(u32, Seen)>> = Mutex::new(Vec::new());
/// The view state the toggle's query saw last (`i64::MIN`: none yet), and how many of its
/// changes were seen.
static LAST_STATE: AtomicI64 = AtomicI64::new(i64::MIN);
static STATE_CHANGES: AtomicUsize = AtomicUsize::new(0);

/// The context's flags a View press that asks nothing is logged with: the title's phone request
/// (`+0xd6`) and what it is checked with (`+0xa8`, an i32: its low byte), the phone up (`+0xd7`,
/// `+0xed`), the forced view (`+0xd0`), the latch (`+0xe9`).
const FLAGS: [usize; 6] = [0xa8, REQUEST, PHONE[0], PHONE[1], FORCED, LATCH];

/// The title's functions, set before the calls are patched.
static TITLE_PRESSED: AtomicUsize = AtomicUsize::new(0);
static TITLE_NEXT: AtomicUsize = AtomicUsize::new(0);
static TITLE_HELD: AtomicUsize = AtomicUsize::new(0);
static TITLE_FILL: AtomicUsize = AtomicUsize::new(0);

type Pressed = unsafe extern "win64" fn(u32, *const usize, u32) -> u8;
type Next = unsafe extern "win64" fn(usize, i32) -> i32;
type Held = unsafe extern "win64" fn(usize) -> u8;
type Fill = unsafe extern "win64" fn(usize);

/// The functions of the title's the hooks call (addresses): the title's, or a test's own.
#[derive(Clone, Copy)]
struct Calls {
    pressed: usize,
    next: usize,
    held: usize,
    fill: usize,
}

impl Calls {
    /// The title's, as set before the calls were patched.
    fn title() -> Self {
        Self {
            pressed: TITLE_PRESSED.load(Relaxed),
            next: TITLE_NEXT.load(Relaxed),
            held: TITLE_HELD.load(Relaxed),
            fill: TITLE_FILL.load(Relaxed),
        }
    }
}

/// The view context as the title has it now, its own fields: nothing read behind a pointer.
///
/// # Safety
/// `context` is the view context the title is updating on this thread; `calls.held` is the
/// title's check of its View step, or a function of its signature.
unsafe fn seen_at(calls: Calls, context: usize) -> Seen {
    // SAFETY: the caller's promise; the fields lie inside the context.
    let read_i32 = |at: usize| unsafe { std::ptr::read_unaligned((context + at) as *const i32) };
    // SAFETY: as above.
    let read_u8 = |at: usize| unsafe { std::ptr::read((context + at) as *const u8) } != 0;
    // SAFETY: the caller's promise; the title's check reads only the context's own fields
    // (`+0xdb`, `+0xdc`, `+0xe6`), and the title asks it with this context in this same update.
    let check = unsafe { std::mem::transmute::<usize, Held>(calls.held)(context) } != 0;
    Seen {
        state: read_i32(STATE),
        distance: read_i32(DISTANCE),
        fourth: read_u8(FOURTH),
        forced: read_u8(FORCED),
        phone: read_u8(REQUEST) || PHONE.iter().any(|&at| read_u8(at)),
        latched: read_u8(LATCH),
        held: check || read_u8(HOLD),
        refused: REFUSALS.iter().any(|&at| read_u8(at)),
    }
}

/// Whether the flag behind `+0x18` holds View's step: read as the title reads it, only where
/// `+0x10` and `+0x18` are not 0.
///
/// # Safety
/// `context` is the view context the title is updating on this thread, at a point where the title
/// reads the same flag in this update: a View press its latch and the View step's other
/// conditions let through (+0x42243a5), or its fill past its state test (+0xae25c0).
unsafe fn flag_at(context: usize) -> bool {
    // SAFETY: the caller's promise; both fields lie inside the context.
    let read_ptr = |at: usize| unsafe { std::ptr::read_unaligned((context + at) as *const usize) };
    let (set, behind) = (read_ptr(HOLD_SET), read_ptr(HOLD_BEHIND));
    // SAFETY: the caller's promise: the title reads the same byte there.
    set != 0 && behind != 0 && unsafe { std::ptr::read(behind as *const u8) } != 0
}

/// Where the patched call goes, on the title's thread inside its update of `context`; its
/// arguments are the title's (`r9` the stub's).
unsafe extern "win64" fn toggle_pressed(count: u32, events: *const usize, action: u32, context: usize) -> u8 {
    // SAFETY: the title's call, its functions set before it was patched.
    unsafe { toggle_pressed_with(Calls::title(), count, events, action, context) }
}

/// [`toggle_pressed`] with the functions it calls.
///
/// # Safety
/// As the title's call: `context` is the view context being updated on this thread, `events` its
/// `count` actions pressed; `calls.pressed`, `calls.next` and `calls.held` are the title's
/// functions, or functions of their signatures.
unsafe fn toggle_pressed_with(calls: Calls, count: u32, events: *const usize, action: u32, context: usize) -> u8 {
    // SAFETY: the caller's promise.
    let title = unsafe { std::mem::transmute::<usize, Pressed>(calls.pressed) };
    // SAFETY: the title's own call, with its own arguments.
    let pressed = |a: u32| unsafe { title(count, events, a) } != 0;
    // SAFETY: the caller's promise.
    let seen = || unsafe { seen_at(calls, context) };
    // SAFETY: the context being updated; asked only for a View press past the latch and the
    // View step's other conditions, where the title reads the same flag in this update.
    let flag = || unsafe { flag_at(context) };
    let next = |from: i32| {
        // SAFETY: the caller's promise; the title calls it with this context in this same update.
        unsafe { std::mem::transmute::<usize, Next>(calls.next)(context, from) }
    };
    // SAFETY: the context the title is updating on this thread.
    let state = i64::from(unsafe { std::ptr::read_unaligned((context + STATE) as *const i32) });
    let was = LAST_STATE.swap(state, Relaxed);
    if was != state && STATE_CHANGES.fetch_add(1, Relaxed) < PROBED_STATES {
        let from = (was != i64::MIN).then_some(was);
        tracing::info!(
            ?from,
            to = state,
            context = format_args!("{context:#x}"),
            "first person: the toggle's query sees the view state change"
        );
    }
    let (yes, asked) = answer(action, pressed, seen, flag, next);
    match asked {
        Some((view, seen, Some(step))) => {
            tracing::info!(
                ?step,
                ?seen,
                view = format_args!("{view:#x}"),
                thread = pengvin_linux::thread::tid(),
                context = format_args!("{context:#x}"),
                "first person: View asks for the title's toggle"
            );
        }
        Some((view, seen, None))
            if first_time(&mut UNASKED.lock().unwrap_or_else(|e| e.into_inner()), (view, seen)) =>
        {
            // SAFETY: the context the title is updating on this thread.
            let [a8, d6, d7, ed, d0, e9] = FLAGS.map(|at| unsafe { std::ptr::read((context + at) as *const u8) });
            tracing::info!(
                ?seen,
                view = format_args!("{view:#x}"),
                flags = format_args!("+0xa8 {a8} +0xd6 {d6} +0xd7 {d7} +0xed {ed} +0xd0 {d0} +0xe9 {e9}"),
                context = format_args!("{context:#x}"),
                "first person: View pressed, no toggle asked"
            );
        }
        Some(_) | None => {}
    }
    u8::from(yes)
}

/// What the log said of the list so far: first person's entry put in, in the normal state (1)
/// and in first person (2); left out, the list full (4).
static LISTED: AtomicU8 = AtomicU8::new(0);

/// Where the update's call to the fill goes: the title's fill, then first person's entry where it
/// goes in.
unsafe extern "win64" fn fill_list(context: usize) {
    // SAFETY: the title's call, its functions set before it was patched.
    unsafe { fill_list_with(Calls::title(), context) }
}

/// [`fill_list`] with the functions it calls.
///
/// # Safety
/// As the title's call: `context` is the view context being updated on this thread; `calls.fill`
/// and `calls.held` are the title's functions, or functions of their signatures.
unsafe fn fill_list_with(calls: Calls, context: usize) {
    // SAFETY: the caller's promise; its own argument.
    unsafe { std::mem::transmute::<usize, Fill>(calls.fill)(context) };
    let field = |at: usize| (context + at) as *mut u32;
    let untold = |bit: u8| LISTED.fetch_or(bit, Relaxed) & bit == 0;
    // SAFETY: the context being updated; asked only in the normal state and first person, where
    // the title's fill, just returned, has read the same flag past its state test.
    let flag = || unsafe { flag_at(context) };
    // SAFETY: the context the title is updating on this thread, its list just filled; the list's
    // fields are inside it, and an entry is written only below `LIST_SLOTS`.
    unsafe {
        let seen = seen_at(calls, context);
        let count = std::ptr::read_unaligned(field(COUNT));
        let shown = std::ptr::read_unaligned(field(SHOWN));
        match with_first_person(seen, count, shown, flag) {
            Some((now, lit)) => {
                std::ptr::write_unaligned(field(CAMERAS + 4 * count as usize), FIRST_PERSON_CAMERA);
                std::ptr::write_unaligned(field(SHOWN), lit);
                std::ptr::write_unaligned(field(COUNT), now);
                if untold(if seen.state == FIRST_PERSON { 2 } else { 1 }) {
                    tracing::info!(
                        state = seen.state,
                        count = now,
                        shown = lit,
                        "first person: the camera menu lists it as a camera of its own"
                    );
                }
            }
            None if count >= LIST_SLOTS && matches!(seen.state, NORMAL | FIRST_PERSON) && untold(4) => {
                tracing::info!(
                    state = seen.state,
                    count,
                    "first person: the camera menu's list is full (the title's fourth offered), no entry for it"
                );
            }
            None => {}
        }
    }
}

/// What a refused patch of ours is, in a word; an error where its write failed after the bytes
/// went in or left the title's pages writable, which is no refusal: the title is not as it was.
fn failed(error: DetourError) -> Result<Patched, DetourError> {
    if matches!(&error, DetourError::Write(_, e) if e.written || !e.left.is_empty()) {
        return Err(error);
    }
    Ok(match error {
        DetourError::NoRoom(..) => Patched::Failed("no room for code near the title's"),
        DetourError::Write(..) => Patched::Failed("the title's code could not be written"),
        DetourError::OtherCode(_) => Patched::Differs,
        DetourError::Length(_) | DetourError::Displacement(_) => Patched::Failed("a malformed patch"),
    })
}

/// Logs and prints what came of one of the three patches; whether it went in, or the error of a
/// write that left the title's code patched or writable.
fn report(what: &str, at: usize, done: Result<Patched, DetourError>, without: &str) -> Result<bool, DetourError> {
    let site = format_args!("title+{at:#x}");
    let why = match done {
        Ok(Patched::Done) => {
            tracing::info!(%site, "first person (title.first_person): {what}");
            println!("first person   {what} ({site})");
            return Ok(true);
        }
        Ok(Patched::Differs) => "the title's bytes differ",
        Ok(Patched::Failed(why)) => why,
        Err(error) => {
            tracing::error!(%site, %error, "first person (title.first_person): the write failed, the title's code left patched or writable");
            return Err(error);
        }
    };
    tracing::warn!(%site, why, "first person (title.first_person): {without}");
    println!("first person   {without} ({site}: {why})");
    Ok(false)
}

/// Patches the title when `title.first_person` asks for it; a line in the log and on standard
/// output for each patch. The camera menu's two go in only after View's, the list's entry only
/// after the list's test. An error: a patch whose write failed after its bytes went in or left
/// the title's pages writable, after which nothing more is patched; not to start the title from.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet.
pub unsafe fn apply_asked(base: usize, size: usize) -> Result<(), DetourError> {
    if !crate::settings::settings().first_person {
        return Ok(());
    }
    // SAFETY: the caller's promise.
    let view = unsafe { hook_toggle(base, size) };
    if !report("View's fourth step, by the title's own toggle", WINDOW + CALL, view, "not patched")? {
        return Ok(());
    }
    // SAFETY: the caller's promise.
    let kept = unsafe { keep_camera(base, size) };
    if !report(
        "the camera menu lists the cameras in first person too, its CAMERA usable",
        LIST + LIST_TEST,
        kept,
        "the camera menu not patched; CAMERA stays greyed out in first person",
    )? {
        return Ok(());
    }
    // SAFETY: the caller's promise.
    let listed = unsafe { list_first_person(base) };
    report(
        "the camera menu lists it as a camera of its own, lit in first person",
        LIST_CALL + LIST_CALL_AT,
        listed,
        "not listed in the camera menu; in first person it lights the camera it came from",
    )?;
    Ok(())
}

/// Has the update's query of the toggle call [`toggle_pressed`].
///
/// # Safety
/// As [`apply_asked`].
unsafe fn hook_toggle(base: usize, size: usize) -> Result<Patched, DetourError> {
    let ends = [
        UPDATE + UPDATE_LEN,
        WINDOW + WINDOW_BYTES.len(),
        GUARDS + GUARDS_BYTES.len(),
        PRESSED + PRESSED_HEAD.len(),
        NEXT + NEXT_HEAD.len(),
        HELD + HELD_HEAD.len(),
    ];
    if ends.iter().any(|&end| end > size) {
        return Ok(Patched::Failed("outside the image"));
    }
    // SAFETY: inside the mapped image (checked above).
    let bytes = |at: usize, len: usize| unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) };
    if fnv(bytes(UPDATE, UPDATE_LEN)) != UPDATE_HASH {
        tracing::warn!("first person: the view update's bytes differ");
        return Ok(Patched::Differs);
    }
    let window = bytes(WINDOW, WINDOW_BYTES.len());
    let checked = check_window(window, bytes(PRESSED, PRESSED_HEAD.len()), bytes(NEXT, NEXT_HEAD.len()))
        .and_then(|()| check_guards(bytes(GUARDS, GUARDS_BYTES.len()), bytes(HELD, HELD_HEAD.len())));
    if let Err(what) = checked {
        tracing::warn!(what, "first person: differs");
        return Ok(Patched::Differs);
    }
    TITLE_PRESSED.store(base + PRESSED, Relaxed);
    TITLE_NEXT.store(base + NEXT, Relaxed);
    TITLE_HELD.store(base + HELD, Relaxed);
    // SAFETY: the title's call, whose bytes were just checked (a whole instruction no branch
    // enters); the stub keeps what the title's function would and goes on to a hook of its
    // signature; nothing runs yet.
    match unsafe {
        crate::detour::call_stub(base + WINDOW + CALL, &WINDOW_BYTES[CALL..], &stub(toggle_pressed as *const () as usize))
    } {
        Ok(()) => Ok(Patched::Done),
        Err(error) => failed(error),
    }
}

/// Has the fill's state test call [`list_stub`]: the camera menu's list in first person too.
///
/// # Safety
/// As [`apply_asked`].
unsafe fn keep_camera(base: usize, size: usize) -> Result<Patched, DetourError> {
    if LIST + LIST_HEAD.len() > size || LIST_CALL + LIST_CALL_BYTES.len() > size {
        return Ok(Patched::Failed("outside the image"));
    }
    // SAFETY: inside the mapped image (checked above).
    let bytes = |at: usize, len: usize| unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) };
    if let Err(what) = check_list(bytes(LIST, LIST_HEAD.len()), bytes(LIST_CALL, LIST_CALL_BYTES.len())) {
        tracing::warn!(what, "first person: the camera menu's list differs");
        return Ok(Patched::Differs);
    }
    let old = &LIST_HEAD[LIST_TEST..LIST_TEST + LIST_TEST_LEN];
    // SAFETY: the title's test, one instruction whose bytes were just checked (no branch enters
    // it); the stub keeps every register; nothing runs yet.
    match unsafe { crate::detour::call_stub(base + LIST + LIST_TEST, old, &list_stub()) } {
        Ok(()) => Ok(Patched::Done),
        Err(error) => failed(error),
    }
}

/// Has the update's call to the fill go to [`fill_list`]: first person an entry of the camera
/// menu's own. After [`keep_camera`], which checked the call's bytes.
///
/// # Safety
/// As [`apply_asked`].
unsafe fn list_first_person(base: usize) -> Result<Patched, DetourError> {
    TITLE_FILL.store(base + LIST, Relaxed);
    let call: &[u8; 5] = LIST_CALL_BYTES[LIST_CALL_AT..].try_into().expect("a five-byte call");
    // SAFETY: the update's call to the fill, whose bytes keep_camera checked (no branch enters
    // it); `fill_list` has the fill's signature and makes the same call with the same argument;
    // nothing runs yet.
    match unsafe { crate::detour::call_site(base + LIST_CALL + LIST_CALL_AT, call, fill_list as *const () as usize) } {
        Ok(()) => Ok(Patched::Done),
        Err(error) => failed(error),
    }
}

#[cfg(test)]
mod tests;
