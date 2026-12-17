use super::buffers::cover;
use super::handles::{handle_of, parts};
use super::*;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{LazyLock, mpsc};
use pengvin_probe::Condvar;
use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
struct Tex(u64);

type Model = Streamed<Tex, u64>;

fn tex(n: u64) -> Option<Arc<Tex>> {
    Some(Arc::new(Tex(n)))
}

fn range(kind: Kind, first: u32, size: u64, n: u64) -> Range {
    Range {
        kind,
        texinfo: 0x1000 + n as usize * 0x40,
        class: 0,
        desc: [0; 14],
        first,
        size,
        levels: 4,
        slices: 1,
        shifted: false,
    }
}

fn count(m: &Model, kind: Premise) -> u64 {
    m.premises()[kind as usize]
}

fn open(m: &Model, handle: u64) -> Option<(u32, usize)> {
    let mut h = locked(m.handles.shard(handle));
    h.slots
        .get(handle)
        .ok()
        .map(|r| (r.changes.iter().map(|c| c.open).sum(), r.changes.len()))
}

fn buffers_of(m: &Model, handle: u64) -> usize {
    m.shelf.buffers_of_handle(handle)
}

fn write(into: &Destination) {
    if let Destination::Buffer(h) = into {
        // SAFETY: the hold's bytes, which this request alone writes.
        unsafe { std::ptr::write_bytes(h.at(), 0x5A, h.len()) };
    }
}

fn land(m: &Model, into: Destination, ok: bool) {
    write(&into);
    if let Some(l) = m.landed(into, ok) {
        assert!(l.bytes().iter().all(|&b| b == 0x5A));
        let (from, to) = l.new;
        let name = l.texture.0;
        m.detiled(l, (from..to).map(|level| (level, 0)), Some(name));
    }
}

fn names(ops: &[Op<Tex, u64>]) -> Vec<String> {
    ops.iter()
        .map(|op| match op {
            Op::Upload { into, upload } => format!("U{}:{upload}", into.0),
            Op::Copy { from, into, pieces } => format!("C{}>{}{pieces:?}", from.0, into.0),
            Op::Shows { first, texture, .. } => format!("S{}@{first}", texture.0),
        })
        .collect()
}

#[test]
fn a_handle_has_its_shape_and_its_record_bits_name_it() {
    let h = handle_of(5, 7);
    assert!(handles::is_handle(h));
    assert_eq!(parts(h), Some((5, 7)));
    assert_eq!(handles::from_record(handles::to_record(h)), h);
    assert!(handles::to_record(h) < 1 << handles::RECORD_BITS);
    let odd = h | 1 << 50;
    assert_eq!(parts(odd), None);
    assert_eq!(
        parts(handles::from_record(handles::to_record(odd))),
        Some((5, 0))
    );
    assert_eq!(parts(0x1234), None);
}

#[test]
fn landed_pieces_join_and_bytes_brought_twice_count_once() {
    let mut landed = BTreeMap::new();
    assert_eq!(cover(&mut landed, 10, 20), (10, false));
    assert_eq!(cover(&mut landed, 30, 40), (10, false));
    assert_eq!(cover(&mut landed, 20, 30), (10, false));
    assert_eq!(landed.into_iter().collect::<Vec<_>>(), [(10, 40)]);
    let mut landed = BTreeMap::new();
    cover(&mut landed, 0, 16);
    assert_eq!(cover(&mut landed, 8, 24), (8, true));
    assert_eq!(cover(&mut landed, 0, 24), (0, true));
}

#[test]
fn a_released_handle_is_stale_and_its_index_moves_to_a_new_generation() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::Whole, 0, 4096, 1), None);
    m.issued(h);
    assert_eq!(open(&m, h), Some((0, 0)));
    m.release(h);
    assert!(!m.reads_pending(h));
    m.release(h);
    assert_eq!(
        count(&m, Premise::Stale),
        2,
        "every use after the release is stale"
    );
    let (index, generation) = parts(h).expect("a handle's shape");
    assert_eq!(
        locked(m.handles.shard(h)).slots.index(index),
        Some((generation.wrapping_add(1).max(1), true))
    );
    assert!(
        !m.reads_pending(HANDLE | u64::from(index)),
        "generation 0 names no record"
    );
    assert!(!m.reads_pending(0x1234), "not of a handle's shape");
    assert_eq!(count(&m, Premise::Unknown), 2);
    let again = m.hand_out(&range(Kind::Whole, 0, 4096, 2), None);
    assert_eq!(
        parts(again),
        Some((index, generation + 1)),
        "the index at its next generation"
    );
}

#[test]
fn with_every_index_in_use_the_handle_names_no_record() {
    let m = Model::with_limit(2);
    let a = m.hand_out(&range(Kind::Whole, 0, 64, 1), None);
    let _b = m.hand_out(&range(Kind::Whole, 0, 64, 2), None);
    assert_eq!(m.hand_out(&range(Kind::Whole, 0, 64, 3), tex(3)), HANDLE);
    assert_eq!(count(&m, Premise::Unknown), 1);
    m.release(a);
    assert_ne!(m.hand_out(&range(Kind::Whole, 0, 64, 4), None), HANDLE);
}

#[test]
fn an_index_at_its_last_generation_is_retired() {
    let m = Model::with_limit(1);
    let hand_out = || m.hand_out(&range(Kind::Whole, 0, 64, 16), None);
    let first = hand_out();
    assert_eq!(parts(first), Some((0, 1)));
    m.release(first);
    let mut last = first;
    for _ in 1..u16::MAX {
        last = hand_out();
        m.release(last);
    }
    assert_eq!(parts(last), Some((0, u16::MAX)));
    assert_eq!(hand_out(), HANDLE, "the index is retired, not reused");
    assert_eq!(count(&m, Premise::Unknown), 1);
    assert!(!m.reads_pending(first));
    assert_eq!(count(&m, Premise::Stale), 1, "the first handle stays stale");
}

#[test]
fn a_read_gets_zeroed_memory_and_completes_its_change_when_its_bytes_land() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::Whole, 0, 3 << 12, 2), tex(1));
    let at = m.read_into(h, 0, 3 << 12) as usize;
    // SAFETY: the buffer's memory, live until its bytes land.
    assert!(
        unsafe { std::slice::from_raw_parts(at as *const u8, 3 << 12) }
            .iter()
            .all(|&b| b == 0)
    );
    m.issued(h);
    assert_eq!(open(&m, h), Some((1, 1)));
    let pieces: Vec<Destination> = (0..3)
        .map(|i| m.destination(at + (i << 12), 1 << 12))
        .collect();
    assert!(pieces.iter().all(|d| matches!(d, Destination::Buffer(_))));
    let mut pieces = pieces.into_iter();
    for d in pieces.by_ref().take(2) {
        land(&m, d, true);
        assert!(m.reads_pending(h), "a byte still to land");
    }
    land(&m, pieces.next().expect("the third piece"), true);
    assert!(!m.reads_pending(h));
    assert_eq!(
        open(&m, h),
        Some((0, 0)),
        "issued, landed and detiled: complete"
    );
    assert_eq!(m.buffered(), 0);
    assert_eq!(names(&m.take()), ["U1:1", "S1@0"]);
    assert_eq!(m.shown(h), Some((0, Arc::new(Tex(1)))));
    m.release(h);
    assert_eq!(m.premises(), [0; 7]);
}

#[test]
fn an_unshown_handle_says_what_its_change_waits_on() {
    let m = Model::default();
    let why = |h| m.unshown_why(h).map(|(w, _)| w);
    let none = m.hand_out(&range(Kind::Whole, 0, 1 << 16, 1), None);
    assert_eq!(why(none), Some(UnshownWhy::NoTexture));
    let h = m.hand_out(&range(Kind::Whole, 0, 2 << 16, 2), tex(1));
    assert_eq!(why(h), Some(UnshownWhy::NotIssued));
    let at = m.read_into(h, 0, 2 << 16) as usize;
    m.issued(h);
    assert_eq!(why(h), Some(UnshownWhy::NotLanded));
    land(&m, m.destination(at, 1 << 16), true);
    assert_eq!(why(h), Some(UnshownWhy::NotLanded), "a piece still to land");
    land(&m, m.destination(at + (1 << 16), 1 << 16), true);
    assert!(m.shown(h).is_some());
    assert_eq!(why(h), Some(UnshownWhy::Landed), "complete: the views' show is queued");
    m.release(h);
    m.release(none);
    assert_eq!(why(h), None, "released");
}

#[test]
fn a_buffer_of_a_released_handle_is_dropped_when_its_bytes_land() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::Whole, 0, 8192, 3), tex(1));
    let at = m.read_into(h, 0, 8192) as usize;
    let d = m.destination(at, 8192);
    m.release(h);
    assert_eq!(
        count(&m, Premise::Unlanded),
        1,
        "released with a read still to land"
    );
    assert_eq!(buffers_of(&m, h), 1, "kept until its bytes land");
    write(&d);
    assert!(
        m.landed(d, true).is_none(),
        "nothing to detile for a released handle"
    );
    assert_eq!(buffers_of(&m, h), 0);
    assert_eq!(m.buffered(), 0);
    assert!(m.take().is_empty());
}

#[test]
fn a_request_past_a_buffer_is_refused_and_title_memory_is_the_titles() {
    let m = Model::default();
    let title = [0u8; 64];
    assert!(matches!(
        m.destination(title.as_ptr() as usize, 64),
        Destination::Title
    ));
    let h = m.hand_out(&range(Kind::Whole, 0, 4096, 4), None);
    let at = m.read_into(h, 0, 4096) as usize;
    assert!(matches!(
        m.destination(at + 2048, 4096),
        Destination::Refused
    ));
    assert!(matches!(m.destination(at - 16, 32), Destination::Refused));
    assert!(matches!(
        m.destination(HANDLE as usize, 32),
        Destination::Refused
    ));
    assert_eq!(count(&m, Premise::Outside), 3);
    assert!(matches!(
        m.destination(title.as_ptr() as usize, 64),
        Destination::Title
    ));
    land(&m, m.destination(at, 4096), true);
    m.issued(h);
    assert_eq!(open(&m, h), Some((0, 0)));
    assert_eq!(m.shown(h), None, "a change with no texture shows nothing");
    m.release(h);
}

#[test]
fn a_request_into_a_freed_read_buffer_is_refused_and_other_memory_is_the_titles() {
    let m = Model::default();
    let stack = [0u8; 64];
    let heap = vec![0u8; 256];
    let title = |at: usize, len| matches!(m.destination(at, len), Destination::Title);
    assert!(title(stack.as_ptr() as usize, 64));
    let h = m.hand_out(&range(Kind::Whole, 0, 0x3000, 5), tex(1));
    let at = m.read_into(h, 0, 0x3000) as usize;
    m.issued(h);
    land(&m, m.destination(at, 0x3000), true);
    assert_eq!((m.buffered(), m.freed_refused()), (0, 0));
    assert!(title(stack.as_ptr() as usize, 64), "a stack is the title's");
    assert!(title(heap.as_ptr() as usize, 256), "host memory is the title's");
    let outside = count(&m, Premise::Outside);
    assert!(matches!(m.destination(at + 0x1000, 64), Destination::Refused));
    assert!(matches!(m.destination(at - 16, 32), Destination::Refused));
    assert_eq!(m.freed_refused(), 2);
    assert_eq!(count(&m, Premise::Outside), outside + 2);
    let h2 = m.hand_out(&range(Kind::Whole, 0, 0x3000, 6), tex(2));
    let again = m.read_into(h2, 0, 0x3000) as usize;
    let d = m.destination(again, 0x3000);
    assert!(matches!(d, Destination::Buffer(_)));
    land(&m, d, true);
    m.release(h);
    m.release(h2);
}

#[test]
fn a_buffer_is_refused_from_its_last_byte_and_its_grave_goes_with_the_oldest_kept_memory() {
    use super::buffers::KEPT_BYTES;
    let m = Model::default();
    let big = KEPT_BYTES / 2 + 1;
    let let_go = |n: u64| {
        let h = m.hand_out(&range(Kind::Whole, 0, big as u64, n), tex(n));
        let at = m.read_into(h, 0, big as u64) as usize;
        m.issued(h);
        let d = m.destination(at, big);
        write(&d);
        (h, at, m.landed(d, true).expect("handed out to detile"))
    };
    let (h, a, l) = let_go(7);
    assert!(matches!(m.destination(a, 16), Destination::Refused), "while detiled");
    m.detiled(l, [(0, 0)], Some(7));
    assert!(matches!(m.destination(a + big - 1, 16), Destination::Refused), "kept");
    assert_eq!(m.shelf.graves_len.load(Relaxed), 1);
    let (h2, b, l2) = let_go(8);
    m.detiled(l2, [(0, 0)], Some(8));
    assert_eq!(m.shelf.graves_len.load(Relaxed), 1, "{a:#x}'s grave went");
    assert!(matches!(m.destination(a, 16), Destination::Title));
    assert!(matches!(m.destination(b, 16), Destination::Refused));
    assert_eq!(m.freed_refused(), 3);
    assert_eq!(m.past_graves(), 1, "{a:#x}, past its grave, counted");
    m.release(h);
    m.release(h2);
}

#[test]
fn a_request_naming_a_buffer_past_its_grave_is_title_memory_counted() {
    use super::buffers::KEPT_BYTES;
    let m = Model::default();
    let big = KEPT_BYTES + 4096;
    let h = m.hand_out(&range(Kind::Whole, 0, big as u64, 9), tex(9));
    let at = m.read_into(h, 0, big as u64) as usize;
    m.issued(h);
    let d = m.destination(at, big);
    write(&d);
    let l = m.landed(d, true).expect("handed out to detile");
    m.detiled(l, [(0, 0)], Some(9));
    assert_eq!(m.shelf.graves_len.load(Relaxed), 0, "evicted at once");
    let other = [0u8; 64];
    assert!(matches!(
        m.destination(other.as_ptr() as usize, 64),
        Destination::Title
    ));
    assert_eq!(m.past_graves(), 0, "no buffer ever held it");
    assert!(matches!(m.destination(at + big - 16, 16), Destination::Title));
    assert!(matches!(m.destination(at, 8), Destination::Title));
    assert_eq!((m.past_graves(), m.freed_refused()), (2, 0));
    m.release(h);
}

#[test]
fn bytes_brought_twice_count_once_and_a_buffer_completes_only_when_covered() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::Whole, 0, 4096, 5), tex(1));
    let at = m.read_into(h, 0, 4096) as usize;
    land(&m, m.destination(at, 2048), true);
    land(&m, m.destination(at, 2048), true);
    assert_eq!(count(&m, Premise::Outside), 1);
    assert_eq!(
        m.buffered(),
        1,
        "4096 bytes said, 2048 covered: not complete"
    );
    land(&m, m.destination(at + 2048, 2048), true);
    assert_eq!(m.buffered(), 0);
}

#[test]
fn a_buffer_whose_last_byte_lands_while_a_request_still_writes_it_waits_for_that_request() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::Whole, 0, 4096, 13), tex(1));
    let at = m.read_into(h, 0, 4096) as usize;
    m.issued(h);
    let overlap = m.destination(at, 2048);
    let (a, b) = (m.destination(at, 2048), m.destination(at + 2048, 2048));
    write(&a);
    assert!(m.landed(a, true).is_none());
    write(&b);
    assert!(
        m.landed(b, true).is_none(),
        "every byte landed, but a request still writes them: no bytes handed out"
    );
    assert_eq!(count(&m, Premise::Outside), 1, "the request still writing");
    assert_eq!(m.buffered(), 1, "the buffer waits for it");
    assert!(
        matches!(m.destination(at, 16), Destination::Refused),
        "no request names a buffer whose every byte has landed"
    );
    assert_eq!(count(&m, Premise::Outside), 2);
    write(&overlap);
    let l = m
        .landed(overlap, true)
        .expect("the last request ended: the buffer is the caller's");
    assert_eq!(count(&m, Premise::Outside), 2, "its overlap counted once");
    assert!(l.bytes().iter().all(|&b| b == 0x5A));
    m.detiled(l, (0..4).map(|level| (level, 0)), Some(1));
    assert_eq!(m.buffered(), 0);
    assert_eq!(open(&m, h), Some((0, 0)));
    assert_eq!(names(&m.take()), ["U1:1", "S1@0"]);
}

#[test]
fn a_request_dropped_unrun_fails_its_bytes_and_the_change_goes_on() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::Whole, 0, 4096, 19), tex(1));
    let at = m.read_into(h, 0, 4096) as usize;
    m.issued(h);
    let (ran, unrun) = (m.destination(at, 2048), m.destination(at + 2048, 2048));
    land(&m, ran, true);
    drop(unrun);
    assert_eq!(m.buffered(), 0, "the buffer ended, failed");
    assert_eq!(buffers_of(&m, h), 0);
    assert!(!m.reads_pending(h), "the change went on without it");
    assert_eq!(open(&m, h), Some((0, 0)));
    assert_eq!(count(&m, Premise::Unlanded), 1);
    assert_eq!(count(&m, Premise::Place), 1, "its levels in no read");
    assert_eq!(names(&m.take()), ["S1@0"]);
    let h = m.hand_out(&range(Kind::Whole, 0, 4096, 20), tex(2));
    let at = m.read_into(h, 0, 4096) as usize;
    m.issued(h);
    let (unrun, last) = (m.destination(at, 2048), m.destination(at + 2048, 2048));
    drop(unrun);
    assert_eq!(m.buffered(), 1, "a byte still to land");
    write(&last);
    assert!(m.landed(last, true).is_none(), "failed: nothing to detile");
    assert_eq!(m.buffered(), 0);
    assert_eq!(open(&m, h), Some((0, 0)));
    assert_eq!(count(&m, Premise::Unlanded), 2);
    assert_eq!(names(&m.take()), ["S2@0"]);
    let h = m.hand_out(&range(Kind::Whole, 0, 4096, 21), tex(3));
    let at = m.read_into(h, 0, 4096) as usize;
    m.issued(h);
    let unrun = m.destination(at, 2048);
    land(&m, m.destination(at, 4096), true);
    assert_eq!(m.buffered(), 1, "it waits for the request still holding it");
    drop(unrun);
    assert_eq!(m.buffered(), 0);
    assert!(!m.reads_pending(h), "the change went on without it");
    assert_eq!(count(&m, Premise::Unlanded), 3);
    assert_eq!(names(&m.take()), ["S3@0"]);
}

#[test]
fn changes_complete_in_the_order_opened_and_keep_their_levels_by_a_card_copy() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::InPlace, 2, 1 << 16, 6), tex(1));
    let first = m.read_into(h, 0x4000, 0x1000) as usize;
    m.issued(h);
    m.set_levels(h, 1, tex(2));
    let grown = m.read_into(h, 0, 0x4000) as usize;
    m.issued(h);
    land(&m, m.destination(grown, 0x4000), true);
    assert_eq!(open(&m, h), Some((1, 2)));
    assert_eq!(m.shown(h), None);
    land(&m, m.destination(first, 0x1000), true);
    assert_eq!(open(&m, h), Some((0, 0)));
    assert_eq!(
        names(&m.take()),
        ["U2:2", "U1:1", "S1@2", "C1>2[(2, 0), (3, 0)]", "S2@1"]
    );
    assert_eq!(m.shown(h), Some((1, Arc::new(Tex(2)))));
    m.set_levels(h, 3, tex(3));
    m.issued(h);
    assert_eq!(names(&m.take()), ["C2>3[(3, 0)]", "S3@3"]);
    m.set_levels(h, 3, tex(4));
    m.issued(h);
    assert!(m.take().is_empty());
    assert_eq!(m.shown(h), Some((3, Arc::new(Tex(3)))));
    assert_eq!(m.premises(), [0; 7]);
}

#[test]
fn ops_given_back_go_ahead_of_those_queued_since_in_their_order() {
    let m = Model::default();
    assert!(!m.queued());
    let h = m.hand_out(&range(Kind::InPlace, 2, 1 << 16, 6), tex(1));
    let first = m.read_into(h, 0x4000, 0x1000) as usize;
    m.issued(h);
    land(&m, m.destination(first, 0x1000), true);
    assert!(m.queued());
    let taken = m.take();
    assert!(!m.queued());
    assert_eq!(names(&taken), ["U1:1", "S1@2"]);
    m.set_levels(h, 3, tex(2));
    m.issued(h);
    m.requeue(taken);
    assert!(m.queued());
    assert_eq!(names(&m.take()), ["U1:1", "S1@2", "C1>2[(3, 0)]", "S2@3"]);
    m.requeue(Vec::new());
    assert!(!m.queued());
}

fn after_a_change_with_no_texture(m: &Model, n: u64, between: u32) -> u64 {
    let h = m.hand_out(&range(Kind::InPlace, 2, 1 << 16, n), tex(1));
    let at = m.read_into(h, 0x4000, 0x1000) as usize;
    m.issued(h);
    land(m, m.destination(at, 0x1000), true);
    assert_eq!(names(&m.take()), ["U1:1", "S1@2"]);
    m.set_levels(h, between, None);
    let at = m.read_into(h, 0, 0x4000) as usize;
    m.issued(h);
    land(m, m.destination(at, 0x4000), true);
    assert!(
        m.take().is_empty(),
        "a change with no texture queues nothing"
    );
    assert_eq!(m.shown(h), Some((2, Arc::new(Tex(1)))));
    h
}

#[test]
fn after_a_change_with_no_texture_only_the_levels_shown_are_copied() {
    let m = Model::default();
    let h = after_a_change_with_no_texture(&m, 11, 0);
    m.set_levels(h, 1, tex(3));
    m.issued(h);
    assert_eq!(names(&m.take()), ["C1>3[(2, 0), (3, 0)]", "S3@1"]);
    assert_eq!(count(&m, Premise::Place), 1, "level 1 kept, never held");
    let m = Model::default();
    let h = after_a_change_with_no_texture(&m, 12, 1);
    m.set_levels(h, 0, tex(3));
    let at = m.read_into(h, 0, 0x1000) as usize;
    m.issued(h);
    land(&m, m.destination(at, 0x1000), true);
    assert_eq!(names(&m.take()), ["U3:3", "C1>3[(2, 0), (3, 0)]", "S3@0"]);
    assert_eq!(count(&m, Premise::Place), 1, "level 1 kept, never held");
}

#[test]
fn reads_and_issues_go_to_the_oldest_change_not_issued() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::InPlace, 2, 1 << 16, 15), tex(1));
    let changes = |m: &Model| {
        let mut handles = locked(m.handles.shard(h));
        let r = handles.slots.get(h).expect("its record");
        r.changes
            .iter()
            .map(|c| (c.issued, c.open))
            .collect::<Vec<_>>()
    };
    m.set_levels(h, 1, tex(2));
    let first = m.read_into(h, 0x4000, 0x1000) as usize;
    m.issued(h);
    assert_eq!(
        changes(&m),
        [(true, 1), (false, 0)],
        "the hand-out's change read and issued first"
    );
    let grown = m.read_into(h, 0, 0x4000) as usize;
    m.issued(h);
    assert_eq!(changes(&m), [(true, 1), (true, 1)]);
    land(&m, m.destination(grown, 0x4000), true);
    land(&m, m.destination(first, 0x1000), true);
    assert_eq!(
        names(&m.take()),
        ["U2:2", "U1:1", "S1@2", "C1>2[(2, 0), (3, 0)]", "S2@1"]
    );
    assert_eq!(m.premises(), [0; 7]);
}

#[test]
fn a_change_whose_buffer_was_not_staged_is_never_shown_and_the_handle_keeps_its_texture() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::InPlace, 2, 1 << 16, 6), tex(1));
    let first = m.read_into(h, 0x4000, 0x1000) as usize;
    m.issued(h);
    land(&m, m.destination(first, 0x1000), true);
    assert_eq!(names(&m.take()), ["U1:1", "S1@2"]);
    m.set_levels(h, 0, tex(2));
    let a = m.read_into(h, 0, 0x2000) as usize;
    let b = m.read_into(h, 0x2000, 0x2000) as usize;
    m.issued(h);
    land(&m, m.destination(a, 0x2000), true);
    let into = m.destination(b, 0x2000);
    write(&into);
    let landed = m.landed(into, true).expect("its bytes landed");
    m.unstaged(landed);
    assert_eq!(open(&m, h), Some((0, 0)), "the change is over");
    assert_eq!(names(&m.take()), ["U2:2"]);
    assert_eq!(m.shown(h), Some((2, Arc::new(Tex(1)))));
    m.set_levels(h, 3, tex(3));
    m.issued(h);
    assert_eq!(names(&m.take()), ["C1>3[(3, 0)]", "S3@3"]);
    assert_eq!(
        m.premises(),
        [0; 7],
        "a staging failure is no premise of the title's"
    );
}

#[test]
fn a_failed_read_leaves_its_levels_out_and_the_change_goes_on() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::Whole, 0, 4096, 7), tex(1));
    let at = m.read_into(h, 0, 4096) as usize;
    m.issued(h);
    land(&m, m.destination(at, 4096), false);
    assert_eq!(count(&m, Premise::Unlanded), 1);
    assert_eq!(
        count(&m, Premise::Place),
        1,
        "the levels it brings are in no read"
    );
    assert_eq!(names(&m.take()), ["S1@0"]);
}

#[test]
fn a_loaded_handle_shows_its_texture_at_once_and_never_changes() {
    let m = Model::default();
    let h = m.hand_out_loaded(&range(Kind::Loaded, 0, 4096, 8), tex(1), Some(9));
    assert_eq!(names(&m.take()), ["U1:9", "S1@0"]);
    assert_eq!(m.shown(h), Some((0, Arc::new(Tex(1)))));
    m.set_levels(h, 1, tex(2));
    m.read_into(h, 0, 16);
    m.issued(h);
    assert!(!m.reads_pending(h));
    assert_eq!(count(&m, Premise::OtherKind), 4);
    assert_eq!(m.hand_out(&range(Kind::Loaded, 0, 16, 9), None), HANDLE);
    assert_eq!(count(&m, Premise::OtherKind), 5);
    m.release(h);
    assert_eq!(m.shown(h), None);
    assert_eq!(count(&m, Premise::Stale), 1);
}

#[test]
fn a_whole_handles_level_set_never_changes() {
    let m = Model::default();
    let h = m.hand_out(&range(Kind::Whole, 0, 4096, 14), tex(1));
    m.set_levels(h, 1, tex(2));
    assert_eq!(
        count(&m, Premise::OtherKind),
        1,
        "levels set on a whole handle"
    );
    assert_eq!(open(&m, h), Some((0, 1)), "the hand-out's change alone");
}

type Probed = Streamed<Probe, Upload>;
struct Probe(&'static Probed);
struct Upload(&'static Probed);

static PROBED: LazyLock<Probed> = LazyLock::new(Streamed::default);
static FULL: LazyLock<Probed> = LazyLock::new(|| Streamed::with_limit(0));
static TEXTURES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static UPLOADS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

fn dropped(m: &Probed, counts: &[AtomicU64; 2]) {
    let held = m.handles.any_locked() || m.kept.try_lock().is_err();
    counts[usize::from(held)].fetch_add(1, SeqCst);
}

impl Drop for Probe {
    fn drop(&mut self) {
        dropped(self.0, &TEXTURES);
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        dropped(self.0, &UPLOADS);
    }
}

#[test]
fn what_the_handles_lock_lets_go_is_dropped_after_it() {
    let m: &'static Probed = &PROBED;
    let probe = || Some(Arc::new(Probe(m)));
    let h = m.hand_out_loaded(&range(Kind::Loaded, 0, 64, 1), probe(), None);
    drop(m.take());
    let stale = m.hand_out(&range(Kind::InPlace, 2, 64, 2), probe());
    m.issued(stale);
    drop(m.take());
    m.release(stale);
    m.set_levels(stale, 1, probe());
    m.release(h);
    let landed = |handle: u64| {
        let at = m.read_into(handle, 0, 64) as usize;
        m.landed(m.destination(at, 64), true)
            .expect("every byte landed")
    };
    let gone = m.hand_out(&range(Kind::Whole, 0, 64, 3), probe());
    let l = landed(gone);
    m.release(gone);
    m.detiled(l, [], Some(Upload(m)));
    let other = m.hand_out(&range(Kind::Whole, 0, 64, 4), probe());
    let l = landed(other);
    locked(m.handles.shard(other))
        .slots
        .get(other)
        .expect("its record")
        .changes[0]
        .id = 99;
    m.detiled(l, [], Some(Upload(m)));
    m.release(other);
    let none = m.hand_out_loaded(&range(Kind::Loaded, 0, 64, 5), None, Some(Upload(m)));
    m.release(none);
    let full: &'static Probed = &FULL;
    let no_record = full.hand_out_loaded(
        &range(Kind::Loaded, 0, 64, 6),
        Some(Arc::new(Probe(full))),
        Some(Upload(full)),
    );
    assert_eq!(no_record, HANDLE);
    assert_eq!(
        TEXTURES.each_ref().map(|c| c.load(SeqCst)),
        [6, 0],
        "the stale change's, both shown, both detiled late and the one with no record: \
         none under the handles' lock"
    );
    assert_eq!(
        UPLOADS.each_ref().map(|c| c.load(SeqCst)),
        [4, 0],
        "every upload unused: none under the handles' lock"
    );
}

fn within<R: Send + 'static>(limit: Duration, f: impl FnOnce() -> R + Send + 'static) -> R {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(limit)
        .expect("finished in time (no deadlock)")
}

#[test]
fn a_request_lands_while_the_handles_lock_is_held() {
    let m = Arc::new(Model::default());
    let h = m.hand_out(&range(Kind::Whole, 0, 8192, 5), None);
    let at = m.read_into(h, 0, 8192) as usize;
    let (held_tx, held_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let holder = {
        let m = m.clone();
        std::thread::spawn(move || {
            let _h = locked(m.handles.shard(h));
            held_tx.send(()).expect("the test waits");
            let _ = go_rx.recv_timeout(Duration::from_secs(30));
        })
    };
    held_rx.recv().expect("the holder has the lock");
    let into_buffer = {
        let m = m.clone();
        within(Duration::from_secs(10), move || {
            let d = m.destination(at, 4096);
            let into_buffer = matches!(d, Destination::Buffer(_));
            write(&d);
            assert!(m.landed(d, true).is_none());
            into_buffer
        })
    };
    go_tx.send(()).expect("the holder waits");
    holder.join().expect("the holder let go");
    assert!(into_buffer);
    assert_eq!(open(&m, h), Some((1, 1)), "half its bytes landed");
    land(&m, m.destination(at + 4096, 4096), true);
    m.issued(h);
    assert_eq!(open(&m, h), Some((0, 0)));
    m.release(h);
}

fn next(rng: &mut u64) -> u64 {
    *rng ^= *rng << 13;
    *rng ^= *rng >> 7;
    *rng ^= *rng << 17;
    *rng
}

enum Job {
    Read(Destination),
    Stop,
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<VecDeque<Job>>,
    ready: Condvar,
    landed: Mutex<u64>,
    progress: Condvar,
}

impl Queue {
    fn push(&self, job: Job) {
        locked(&self.jobs).push_back(job);
        self.ready.notify_one();
    }

    fn landed(&self) -> u64 {
        *locked(&self.landed)
    }

    fn wait_past(&self, seen: u64) {
        let mut landed = locked(&self.landed);
        while *landed == seen {
            landed = self
                .progress
                .wait(landed)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn worker(m: &Model, q: &Queue) {
    loop {
        let job = {
            let mut jobs = locked(&q.jobs);
            loop {
                if let Some(job) = jobs.pop_front() {
                    break job;
                }
                jobs = q.ready.wait(jobs).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Job::Read(into) = job else { break };
        land(m, into, true);
        *locked(&q.landed) += 1;
        q.progress.notify_all();
    }
}

#[derive(Clone, Copy)]
struct Load {
    textures: u64,
    sizes: (u64, u64),
    chunk: u64,
    window: usize,
}

fn read(m: &Model, q: &Queue, handle: u64, lens: &[u64], chunk: u64) -> u64 {
    let (mut offset, mut requests) = (0, 0);
    for &len in lens {
        let at = m.read_into(handle, offset, len) as usize;
        for from in (0..len).step_by(chunk as usize) {
            let n = chunk.min(len - from);
            q.push(Job::Read(m.destination(at + from as usize, n as usize)));
            requests += 1;
        }
        offset += len;
    }
    requests
}

fn retire(m: &Model, q: &Queue, window: &mut VecDeque<u64>, keep: usize) {
    while window.len() > keep {
        let handle = window[0];
        let seen = q.landed();
        if m.reads_pending(handle) {
            q.wait_past(seen);
            continue;
        }
        assert_eq!(
            open(m, handle),
            Some((0, 0)),
            "handle {handle:#x}: complete once its reads landed"
        );
        assert_eq!(
            buffers_of(m, handle),
            0,
            "handle {handle:#x}: no buffer left"
        );
        m.release(handle);
        window.pop_front();
    }
}

fn stream(m: &Model, q: &Queue, load: &Load, newest: &AtomicU64) -> (Vec<u64>, u64) {
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let (mut window, mut handles, mut requests) = (VecDeque::new(), Vec::new(), 0);
    for n in 0..load.textures {
        let mut size = || load.sizes.0 + next(&mut rng) % (load.sizes.1 - load.sizes.0 + 1);
        let lens: Vec<u64> = (0..1 + n % 3).map(|_| size()).collect();
        let grown = size();
        let in_place = n % 3 == 1;
        let total: u64 = lens.iter().sum::<u64>() + grown;
        let (kind, first) = if in_place {
            (Kind::InPlace, 2)
        } else {
            (Kind::Whole, 0)
        };
        let handle = m.hand_out(&range(kind, first, total, n), tex(2 * n));
        requests += read(m, q, handle, &lens, load.chunk);
        m.issued(handle);
        if in_place {
            m.set_levels(handle, 1, tex(2 * n + 1));
            requests += read(m, q, handle, &[grown], load.chunk);
            m.issued(handle);
        }
        newest.store(handle, Relaxed);
        window.push_back(handle);
        handles.push(handle);
        retire(m, q, &mut window, load.window);
    }
    retire(m, q, &mut window, 0);
    (handles, requests)
}

#[test]
fn eight_storage_workers_land_every_read_and_leave_consistent_state() {
    let load = Load {
        textures: 96,
        sizes: (1, 24 << 10),
        chunk: 4 << 10,
        window: 16,
    };
    let (m, handles, requests) = within(Duration::from_secs(120), move || {
        let (m, q) = (Model::default(), Queue::default());
        let (stop, newest) = (AtomicBool::new(false), AtomicU64::new(0));
        let (handles, requests) = std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| worker(&m, &q));
            }
            for _ in 0..2 {
                s.spawn(|| {
                    while !stop.load(Relaxed) {
                        let handle = newest.load(Relaxed);
                        if handle != 0 {
                            let _ = m.shown(handle);
                        }
                        std::hint::spin_loop();
                    }
                });
            }
            let done = stream(&m, &q, &load, &newest);
            stop.store(true, SeqCst);
            for _ in 0..8 {
                q.push(Job::Stop);
            }
            done
        });
        (m, handles, requests)
    });
    assert_eq!(handles.len(), 96);
    assert!(requests >= 96);
    for kind in Premise::ALL.into_iter().filter(|&k| k != Premise::Stale) {
        assert_eq!(count(&m, kind), 0, "premise {}", kind.name());
    }
    assert_eq!(
        m.buffered(),
        0,
        "every buffer registered was landed and dropped"
    );
    assert!(m.shelf.is_empty());
    assert_eq!(
        m.handles.record_count(),
        0,
        "every handle released"
    );
    let shows = m
        .take()
        .iter()
        .filter(|op| matches!(op, Op::Shows { .. }))
        .count();
    assert_eq!(
        shows,
        96 + 32,
        "one exchange per change: 96 hand-outs, 32 growths"
    );
    for &handle in &handles {
        let mut h = locked(m.handles.shard(handle));
        let (index, generation) = parts(handle).expect("a handle's shape");
        let (next, free) = h.slots.index(index).expect("an index handed out");
        assert!(
            free && next != generation,
            "handle {handle:#x}: its index moved on at its release"
        );
        assert_eq!(h.slots.get(handle).err(), Some(Premise::Stale));
    }
}

fn own_reads(m: &Model, thread: u64, textures: u64) -> (Vec<u64>, u64) {
    let mut rng = 0xA076_1D64_78BD_642Fu64 ^ (thread + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let (mut handles, mut early) = (Vec::new(), 0);
    for n in 0..textures {
        let lens: Vec<u64> = (0..1 + next(&mut rng) % 3)
            .map(|_| 1 + next(&mut rng) % (24 << 10))
            .collect();
        let total: u64 = lens.iter().sum::<u64>() * 2;
        let in_place = n % 2 == 1;
        let (kind, first) = if in_place {
            (Kind::InPlace, 3)
        } else {
            (Kind::Whole, 0)
        };
        let name = thread << 32 | n << 1;
        let handle = m.hand_out(&range(kind, first, total, thread << 32 | n), tex(name));
        let mut requests = Vec::new();
        let register = |lens: &[u64], requests: &mut Vec<Destination>| {
            let mut offset = 0;
            for &len in lens {
                let at = m.read_into(handle, offset, len) as usize;
                for from in (0..len).step_by(4096) {
                    requests.push(m.destination(at + from as usize, 4096.min(len - from) as usize));
                }
                offset += len;
            }
        };
        register(&lens, &mut requests);
        if n % 4 == 0 {
            m.issued(handle);
        }
        if in_place {
            if n % 4 != 0 {
                m.issued(handle);
            }
            m.set_levels(handle, 2, tex(name | 1));
            register(&lens, &mut requests);
        }
        for i in (1..requests.len()).rev() {
            requests.swap(i, next(&mut rng) as usize % (i + 1));
        }
        let last = requests.pop().expect("a request");
        for d in requests {
            land(m, d, true);
        }
        if n % 8 == 7 {
            m.release(handle);
            early += 1;
            land(m, last, true);
        } else {
            land(m, last, true);
            if n % 4 != 0 || in_place {
                m.issued(handle);
            }
            assert!(!m.reads_pending(handle));
            assert_eq!(
                open(m, handle),
                Some((0, 0)),
                "handle {handle:#x}: complete once issued and landed"
            );
            let (first, texture) = m.shown(handle).expect("a texture shown");
            assert_eq!(
                (first, texture.0 & 1),
                if in_place { (2, 1) } else { (0, 0) }
            );
            m.release(handle);
        }
        handles.push(handle);
    }
    (handles, early)
}

#[test]
fn eight_threads_register_land_and_complete_their_own_reads() {
    let (m, handles, early) = within(Duration::from_secs(120), || {
        let m = Model::default();
        let (handles, early) = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|t| {
                    s.spawn({
                        let m = &m;
                        move || own_reads(m, t, 64)
                    })
                })
                .collect();
            threads
                .into_iter()
                .fold((Vec::new(), 0), |(mut all, early), t| {
                    let (handles, e) = t.join().expect("a thread finished");
                    all.extend(handles);
                    (all, early + e)
                })
        });
        (m, handles, early)
    });
    assert_eq!(handles.len(), 8 * 64);
    assert_eq!(
        count(&m, Premise::Unlanded),
        early,
        "only the handles released early had reads to land"
    );
    for kind in Premise::ALL.into_iter().filter(|&k| k != Premise::Unlanded) {
        assert_eq!(count(&m, kind), 0, "premise {}", kind.name());
    }
    assert_eq!(
        m.buffered(),
        0,
        "every buffer registered was landed and dropped"
    );
    assert!(m.shelf.is_empty());
    let mut unique = handles.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        handles.len(),
        "an index comes back at a new generation: no value twice"
    );
    assert!(
        handles.iter().all(|&h| open(&m, h).is_none()),
        "every handle released"
    );
}


const CONTENT: kept::Content = kept::Content { name_hash: 0x94 };

fn tex_bytes(t: &Tex) -> Option<u64> {
    Some(t.0 << 20)
}

fn kept_model(cap_mb: u64) -> Model {
    let m = Model::default();
    m.keep_textures(cap_mb << 20, tex_bytes, |_| true, true);
    m.kept_look(Some(kept::Room::default()));
    m
}

fn read_whole(m: &Model, handle: u64, size: u64) {
    assert!(m.wants_reads(handle));
    let at = m.read_into(handle, 0, size) as usize;
    m.issued(handle);
    land(m, m.destination(at, size as usize), true);
}

#[test]
fn off_by_default_a_texture_let_go_goes_and_nothing_is_found() {
    let m = Model::default();
    assert!(m.kept_stats().is_none());
    let t = tex(1).unwrap();
    let h = m.hand_out(&range(Kind::Whole, 1, 4096, 1), Some(t.clone()));
    m.named(h, CONTENT);
    read_whole(&m, h, 4096);
    m.take();
    m.release(h);
    assert_eq!(Arc::strong_count(&t), 1, "ours only: let go");
    assert!(
        m.hand_out_kept(&range(Kind::Whole, 1, 4096, 2), CONTENT)
            .is_none()
    );
    let off = kept_model(0);
    assert!(off.kept_stats().is_none(), "a ceiling of 0 is no store");
}

#[test]
fn a_released_whole_texture_is_kept_and_a_handle_of_its_content_shows_it_with_no_read() {
    let m = kept_model(512);
    let t = tex(3).unwrap();
    let r = range(Kind::Whole, 1, 4096, 1);
    assert!(
        m.hand_out_kept(&r, CONTENT).is_none(),
        "not in the store yet"
    );
    let h = m.hand_out(&r, Some(t.clone()));
    m.named(h, CONTENT);
    read_whole(&m, h, 4096);
    assert_eq!(names(&m.take()), ["U3:3", "S3@1"]);
    m.release(h);
    let s = m.kept_stats().unwrap();
    assert_eq!((s.entered, s.kept, s.kept_bytes), (1, 1, 3 << 20));
    assert_eq!(Arc::strong_count(&t), 2, "ours and the store's");

    let again = range(Kind::Whole, 1, 4096, 7);
    let h2 = m.hand_out_kept(&again, CONTENT).expect("found");
    assert!(!m.wants_reads(h2));
    assert!(m.shown(h2).is_none(), "shown at its issue, in its turn");
    m.issued(h2);
    assert_eq!(names(&m.take()), ["S3@1"]);
    let (first, shown) = m.shown(h2).unwrap();
    assert_eq!(first, 1);
    assert!(Arc::ptr_eq(&shown, &t));
    let s = m.kept_stats().unwrap();
    assert_eq!((s.from_kept, s.kept), (1, 0));

    assert!(
        m.hand_out_kept(&range(Kind::Whole, 0, 8192, 8), CONTENT)
            .is_none()
    );
    let mut other_desc = range(Kind::Whole, 1, 4096, 9);
    other_desc.desc[0] = 5;
    assert!(m.hand_out_kept(&other_desc, CONTENT).is_none());
    assert_eq!(m.kept_stats().unwrap().other_desc, 1);
    assert_eq!(count(&m, Premise::Place), 0);
}

#[test]
fn an_in_place_handle_that_drops_and_grows_again_gets_its_old_texture_back_with_no_copy() {
    let m = kept_model(512);
    let r = range(Kind::InPlace, 2, 1 << 16, 1);
    let h = m.hand_out(&r, tex(2));
    m.named(h, CONTENT);
    read_whole(&m, h, 1 << 16);
    m.take();
    m.set_levels(h, 1, tex(1));
    read_whole(&m, h, 1 << 16);
    assert_eq!(names(&m.take()), ["U1:1", "C2>1[(2, 0), (3, 0)]", "S1@1"]);
    assert_eq!(m.kept_stats().unwrap().kept, 1);
    assert!(m.set_levels_kept(h, 2));
    assert!(!m.wants_reads(h));
    m.issued(h);
    assert_eq!(names(&m.take()), ["S2@2"]);
    assert_eq!(m.shown(h).unwrap().0, 2);
    let s = m.kept_stats().unwrap();
    assert_eq!((s.from_kept, s.kept, s.kept_bytes), (1, 1, 1 << 20));
    assert!(m.set_levels_kept(h, 1));
    m.issued(h);
    assert_eq!(names(&m.take()), ["S1@1"]);
    let w = m.hand_out(&range(Kind::Whole, 2, 64, 2), tex(9));
    m.named(w, CONTENT);
    assert!(!m.set_levels_kept(w, 1));
}

#[test]
fn a_texture_missing_pieces_never_enters_and_a_handle_released_before_its_found_change_lets_it_go()
{
    let m = kept_model(512);
    let r = range(Kind::Whole, 1, 4096, 1);
    let h = m.hand_out(&r, tex(4));
    m.named(h, CONTENT);
    let at = m.read_into(h, 0, 4096) as usize;
    m.issued(h);
    let d = m.destination(at, 4096);
    write(&d);
    let l = m.landed(d, true).unwrap();
    m.detiled(l, [(1, 0), (2, 0)], Some(4));
    assert_eq!(count(&m, Premise::Place), 1);
    m.release(h);
    assert_eq!(m.kept_stats().unwrap().entered, 0, "not whole: not named");

    let h = m.hand_out(&r, tex(5));
    m.named(h, CONTENT);
    read_whole(&m, h, 4096);
    m.release(h);
    let h2 = m.hand_out_kept(&r, CONTENT).unwrap();
    assert_eq!(m.kept_stats().unwrap().kept, 0);
    m.release(h2);
    assert_eq!(m.kept_stats().unwrap().kept, 1, "kept again");
    assert!(m.hand_out_kept(&r, CONTENT).is_some());
}

fn read_part(m: &Model, handle: u64, size: u64, pieces: &[(u32, u32)], name: u64) {
    let at = m.read_into(handle, 0, size) as usize;
    m.issued(handle);
    let d = m.destination(at, size as usize);
    write(&d);
    let l = m.landed(d, true).unwrap();
    m.detiled(l, pieces.iter().copied(), Some(name));
}

#[test]
fn a_change_that_keeps_levels_and_misses_one_of_its_own_never_enters() {
    let m = kept_model(512);
    let r = range(Kind::InPlace, 2, 1 << 16, 1);
    let h = m.hand_out(&r, tex(2));
    m.named(h, CONTENT);
    read_whole(&m, h, 1 << 16);
    assert_eq!(m.kept_stats().unwrap().entered, 1, "levels 2.. whole");
    m.take();
    m.set_levels(h, 1, tex(1));
    read_part(&m, h, 1 << 16, &[], 1);
    assert_eq!(count(&m, Premise::Place), 1, "level 1 missing");
    assert_eq!(names(&m.take()), ["U1:1", "C2>1[(2, 0), (3, 0)]", "S1@1"]);
    assert_eq!(
        m.kept_stats().unwrap().entered,
        1,
        "the copy is whole, level 1 is not: (content, 1) not entered"
    );
    m.release(h);
    assert!(
        m.hand_out_kept(&range(Kind::InPlace, 1, 1 << 16, 2), CONTENT)
            .is_none(),
        "nothing of the content at level 1"
    );
}

#[test]
fn a_change_that_copies_from_a_texture_missing_pieces_never_enters() {
    let m = kept_model(512);
    let r = range(Kind::InPlace, 2, 1 << 16, 1);
    let h = m.hand_out(&r, tex(2));
    m.named(h, CONTENT);
    read_part(&m, h, 1 << 16, &[(2, 0)], 2);
    assert_eq!(count(&m, Premise::Place), 1);
    assert_eq!(m.kept_stats().unwrap().entered, 0);
    m.take();
    m.set_levels(h, 1, tex(1));
    read_whole(&m, h, 1 << 16);
    assert_eq!(names(&m.take()), ["U1:1", "C2>1[(2, 0), (3, 0)]", "S1@1"]);
    assert_eq!(
        m.kept_stats().unwrap().entered,
        0,
        "its source was not whole"
    );
    m.release(h);
    assert!(
        m.hand_out_kept(&range(Kind::InPlace, 1, 1 << 16, 2), CONTENT)
            .is_none()
    );
}

#[test]
fn two_handles_of_one_content_share_its_texture_and_the_ceiling_lets_the_oldest_go() {
    let m = kept_model(8);
    let r = range(Kind::Whole, 0, 4096, 1);
    let a = m.hand_out(&r, tex(4));
    m.named(a, CONTENT);
    read_whole(&m, a, 4096);
    let b = m.hand_out_kept(&r, CONTENT).expect("shown by a");
    m.issued(b);
    assert_eq!(m.kept_stats().unwrap().from_shown, 1);
    m.release(a);
    assert_eq!(m.kept_stats().unwrap().kept, 0, "b still shows it");
    m.release(b);
    assert_eq!(m.kept_stats().unwrap().kept_bytes, 4 << 20);
    for (n, index) in [(4u64, 1u32), (4, 2)] {
        let c = kept::Content {
            name_hash: 0x900 + u64::from(index),
        };
        let h = m.hand_out(&range(Kind::Whole, 0, 4096, u64::from(index) + 1), tex(n));
        m.named(h, c);
        read_whole(&m, h, 4096);
        m.release(h);
    }
    let s = m.kept_stats().unwrap();
    assert_eq!((s.kept, s.dropped), (2, 1));
    assert!(m.hand_out_kept(&r, CONTENT).is_none(), "the oldest went");
    m.kept_look(None);
    assert_eq!(m.kept_stats().unwrap().kept, 0);
}

#[test]
fn holding_one_handle_shard_does_not_block_another_shard() {
    let m = Arc::new(Model::default());
    let a = m.hand_out(&range(Kind::Whole, 0, 4096, 1), tex(1));
    let b = m.hand_out(&range(Kind::Whole, 0, 4096, 2), tex(2));
    assert_ne!(
        handle_shard_of(a),
        handle_shard_of(b),
        "consecutive hand-outs land on distinct handle shards"
    );
    let (held_tx, held_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let holder = {
        let m = m.clone();
        std::thread::spawn(move || {
            let _g = locked(m.handles.shard(a));
            held_tx.send(()).expect("the test waits");
            let _ = go_rx.recv_timeout(Duration::from_secs(30));
        })
    };
    held_rx.recv().expect("holder acquired shard a");
    {
        let m = m.clone();
        within(Duration::from_secs(5), move || {
            let at = m.read_into(b, 0, 4096) as usize;
            m.issued(b);
            assert!(m.reads_pending(b));
            land(&m, m.destination(at, 4096), true);
            assert!(!m.reads_pending(b));
            assert_eq!(m.shown(b), Some((0, Arc::new(Tex(2)))));
            m.release(b);
        });
    }
    go_tx.send(()).expect("holder waits");
    holder.join().expect("holder released");
    m.release(a);
    assert!(m.shelf.is_empty());
    assert_eq!(m.handles.record_count(), 0);
}

#[test]
fn holding_one_buffer_shard_does_not_block_another_shard_or_title_destination() {
    use super::buffers::buffer_shard_of;
    let m = Arc::new(Model::default());
    let h1 = m.hand_out(&range(Kind::Whole, 0, 4096, 1), tex(1));
    let h2 = m.hand_out(&range(Kind::Whole, 0, 4096, 2), tex(2));
    let a = m.read_into(h1, 0, 4096) as usize;
    let mut extras = Vec::new();
    let b = loop {
        let p = m.read_into(h2, 0, 4096) as usize;
        if buffer_shard_of(p) != buffer_shard_of(a) {
            break p;
        }
        extras.push(p);
    };
    for p in extras {
        land(&m, m.destination(p, 4096), true);
    }
    let (held_tx, held_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let holder = {
        let m = m.clone();
        std::thread::spawn(move || {
            let _g = locked(m.shelf.shard(a));
            held_tx.send(()).expect("the test waits");
            let _ = go_rx.recv_timeout(Duration::from_secs(30));
        })
    };
    held_rx.recv().expect("holder acquired buffer shard a");
    {
        let m = m.clone();
        within(Duration::from_secs(5), move || {
            // An address outside the shelf's span never touches any buffer shard.
            assert!(matches!(m.destination(0x1000, 4096), Destination::Title));
            // Exact-start lookup and completion on another buffer shard proceed unblocked.
            let d = m.destination(b, 4096);
            assert!(matches!(d, Destination::Buffer(_)));
            land(&m, d, true);
        });
    }
    go_tx.send(()).expect("holder waits");
    holder.join().expect("holder released");
    m.issued(h1);
    m.issued(h2);
    land(&m, m.destination(a, 4096), true);
    m.release(h1);
    m.release(h2);
    assert!(m.shelf.is_empty());
    assert_eq!(m.handles.record_count(), 0);
}

#[test]
fn kept_entry_is_published_only_after_its_copy_and_show_ops_are_queued() {
    let m = Arc::new(kept_model(512));
    let t1 = tex(1).unwrap();
    let t2 = tex(2).unwrap();
    let a = m.hand_out(&range(Kind::InPlace, 3, 4096, 1), Some(t1.clone()));
    m.named(a, CONTENT);
    read_whole(&m, a, 4096);
    m.take();

    // Grow handle A from level 3 to level 2: completing queues Copy(t1->t2) + Shows(A, t2)
    // and enters t2 into `kept` under (CONTENT, first=2).
    m.set_levels(a, 2, Some(t2.clone()));
    let at = m.read_into(a, 0, 4096) as usize;
    land(&m, m.destination(at, 4096), true);
    assert_eq!(names(&m.take()), ["U2:2"]);

    // Hold `kept` while A completes: Copy + Shows must reach `ops` before `complete` blocks
    // waiting to enter t2 into `kept`, so no concurrent `hand_out_kept` can observe t2 first.
    let kept_guard = locked(&m.kept);
    let completer = {
        let m = m.clone();
        std::thread::spawn(move || m.issued(a))
    };
    {
        let m = m.clone();
        within(Duration::from_secs(5), move || {
            while !m.queued() {
                std::thread::yield_now();
            }
        });
    }
    let before_kept = names(&m.take());
    assert_eq!(
        before_kept,
        ["C1>2[(3, 0)]", "S2@2"],
        "Copy and Shows must be queued before entering t2 into kept"
    );
    drop(kept_guard);
    completer.join().expect("completer finished");

    // A second handle reusing t2 from `kept` can now only queue its Shows after Copy.
    let b = m
        .hand_out_kept(&range(Kind::InPlace, 2, 4096, 2), CONTENT)
        .expect("t2 entered into kept");
    m.issued(b);
    assert_eq!(names(&m.take()), ["S2@2"]);

    m.release(a);
    m.release(b);
    assert!(m.shelf.is_empty());
    assert_eq!(m.handles.record_count(), 0);
}

#[test]
fn title_destination_inside_global_span_skips_buffer_shards_whose_span_excludes_it() {
    use super::buffers::buffer_shard_of;
    let m = Arc::new(Model::default());
    let h1 = m.hand_out(&range(Kind::Whole, 0, 4096, 1), tex(1));
    let mut ptrs = Vec::new();
    let mut dummies: Vec<Vec<u8>> = Vec::new();
    let (lo, hi, probe) = loop {
        let p = m.read_into(h1, 0, 4096) as usize;
        ptrs.push(p);
        dummies.push(vec![0u8; 4096]);
        let lo = *ptrs.iter().min().unwrap();
        let hi = *ptrs.iter().max().unwrap();
        if buffer_shard_of(lo) != buffer_shard_of(hi)
            && let Some(probe) = dummies
                .iter()
                .map(|d| d.as_ptr() as usize)
                .find(|&addr| addr >= lo + 4096 && addr + 64 <= hi)
        {
            break (lo, hi, probe);
        }
    };
    // Release every buffer except `lo` and `hi` so `lo`'s shard span shrinks to `[lo, lo+4096)`.
    for p in ptrs {
        if p != lo && p != hi {
            land(&m, m.destination(p, 4096), true);
        }
    }
    // `probe` is a live heap allocation strictly inside `[lo+4096, hi)`: inside the shelf's
    // global span, not a buffer or grave, and outside both `lo`'s and `hi`'s per-shard spans.
    let (held_tx, held_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let holder = {
        let m = m.clone();
        std::thread::spawn(move || {
            let _g = locked(m.shelf.shard(lo));
            held_tx.send(()).expect("the test waits");
            let _ = go_rx.recv_timeout(Duration::from_secs(30));
        })
    };
    held_rx.recv().expect("holder acquired shard lo");
    {
        let m = m.clone();
        within(Duration::from_secs(5), move || {
            assert!(matches!(m.destination(probe, 64), Destination::Title));
        });
    }
    go_tx.send(()).expect("holder waits");
    holder.join().expect("holder released");
    drop(dummies);
    m.issued(h1);
    land(&m, m.destination(lo, 4096), true);
    land(&m, m.destination(hi, 4096), true);
    m.release(h1);
    assert!(m.shelf.is_empty());
    assert_eq!(m.handles.record_count(), 0);
}
