use std::cell::Cell;
use std::io;
use std::ops::Range;
use std::sync::PoisonError;
use pengvin_probe::Mutex;

use pengvin_linux::mem::{Left, PatchError};

use crate::near::{absolute_jump, emit_near_stub, jump};

const JMP: u8 = 0xE9;
const CALL: u8 = 0xE8;
const INT3: u8 = 0xCC;

#[derive(Debug, Clone, Copy)]
pub struct Entry<'a> {
    pub name: &'a str,
    pub at: usize,
    pub expected: &'a [u8],
    pub with: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    pub name: &'a str,
    pub at: usize,
    pub expected: [u8; 5],
    pub with: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Replaced {
    pub at: usize,
    pub relay: Option<usize>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReplaceError {
    #[error("{name}: an entry replaced whole is five bytes or more, not {len}")]
    Length { name: String, len: usize },
    #[error("{name} at {at:#x}: {} is not a direct call (E8 and a 32-bit displacement)", hex(.expected))]
    NotACall {
        name: String,
        at: usize,
        expected: [u8; 5],
    },
    #[error("{name} at {at:#x} holds {}, not {}", hex(.found), hex(.expected))]
    OtherCode {
        name: String,
        at: usize,
        expected: Vec<u8>,
        found: Vec<u8>,
    },
    #[error("{name} at {at:#x} overlaps {other}, already replaced or in the same group")]
    Overlap {
        name: String,
        at: usize,
        other: String,
    },
    #[error("{name} at {at:#x}: {len} bytes from there run past the end of the address space")]
    PastTheEnd { name: String, at: usize, len: usize },
    #[error("{name} at {at:#x}: no stub memory within reach of a 32-bit jump")]
    NoRoom { name: String, at: usize },
    #[error(
        "{name} at {at:#x} cannot be written ({source}); the group's earlier writes were put back"
    )]
    Write {
        name: String,
        at: usize,
        source: io::Error,
    },
    #[error("{name} at {at:#x} cannot be written ({source}); {}", left(.live, .writable))]
    NotPutBack {
        name: String,
        at: usize,
        source: io::Error,
        live: Vec<(String, usize)>,
        writable: Vec<Range<usize>>,
    },
}

fn left(live: &[(String, usize)], writable: &[Range<usize>]) -> String {
    let mut said = Vec::new();
    if live.is_empty() {
        said.push("the group's writes were put back".to_owned());
    } else {
        let named = live
            .iter()
            .map(|(name, at)| format!("{name} at {at:#x}"))
            .collect::<Vec<_>>()
            .join(", ");
        said.push(format!(
            "the title's code could not be put back at {named}, which stays replaced"
        ));
    }
    if !writable.is_empty() {
        let pages = writable
            .iter()
            .map(|r| format!("{:#x}..{:#x}", r.start, r.end))
            .collect::<Vec<_>>()
            .join(", ");
        said.push(format!(
            "{pages} could not be closed again and stay writable"
        ));
    }
    said.join("; ")
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

static PLACED: Mutex<Vec<(Range<usize>, String)>> = Mutex::new(Vec::new());

struct Write<'a> {
    name: &'a str,
    at: usize,
    old: Vec<u8>,
    new: Vec<u8>,
    relay: Option<usize>,
}

type Planned<'a> = (&'a str, usize, &'a [u8], usize, u8);

/// # Safety
/// As [`replace_all`]: each `at` is mapped, `expected.len()` bytes.
unsafe fn checked<'a>(
    entries: &[Entry<'a>],
    calls: &'a [Call<'a>],
    placed: &[(Range<usize>, String)],
) -> Result<Vec<Planned<'a>>, ReplaceError> {
    let mut plan: Vec<Planned<'a>> = Vec::with_capacity(entries.len() + calls.len());
    for e in entries {
        if e.expected.len() < 5 {
            return Err(ReplaceError::Length {
                name: e.name.to_owned(),
                len: e.expected.len(),
            });
        }
        plan.push((e.name, e.at, e.expected, e.with, JMP));
    }
    for c in calls {
        if c.expected[0] != CALL {
            return Err(ReplaceError::NotACall {
                name: c.name.to_owned(),
                at: c.at,
                expected: c.expected,
            });
        }
        plan.push((c.name, c.at, &c.expected, c.with, CALL));
    }

    for (i, &(name, at, expected, _, _)) in plan.iter().enumerate() {
        let end = at
            .checked_add(expected.len())
            .ok_or_else(|| ReplaceError::PastTheEnd {
                name: name.to_owned(),
                at,
                len: expected.len(),
            })?;
        let range = at..end;
        let earlier = plan[..i].iter().map(|&(n, a, x, _, _)| (a..a + x.len(), n));
        let before = placed.iter().map(|(r, n)| (r.clone(), n.as_str()));
        if let Some((_, other)) = before
            .chain(earlier)
            .find(|(r, _)| r.start < range.end && range.start < r.end)
        {
            return Err(ReplaceError::Overlap {
                name: name.to_owned(),
                at,
                other: other.to_owned(),
            });
        }
        // SAFETY: mapped code, by contract.
        let found = unsafe { std::slice::from_raw_parts(at as *const u8, expected.len()) };
        if found != expected {
            return Err(ReplaceError::OtherCode {
                name: name.to_owned(),
                at,
                expected: expected.to_vec(),
                found: found.to_vec(),
            });
        }
    }
    Ok(plan)
}

/// # Safety
/// Each [`Entry::at`] and [`Call::at`] is mapped, `expected.len()` bytes from there, and nothing
/// writes them meanwhile.
pub unsafe fn check_all(entries: &[Entry], calls: &[Call]) -> Result<(), ReplaceError> {
    let placed = PLACED.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: as this function's contract.
    unsafe { checked(entries, calls, &placed) }.map(drop)
}

/// # Safety
/// Each [`Entry::at`] is the start of a mapped title function at least `expected.len()` long,
/// whose `expected` bytes no other branch jumps into (past the jump they become `int3`); each
/// [`Call::at`] is a direct call in mapped code. Each `with` has the signature of the function it
/// stands in for, does all of it that the callers rely on, and lives for the process. No thread
/// executes any of those bytes while they are written (the writes are not atomic): replacements
/// go in before the title's entry point runs, as every hook in `apps/pengvin/src/run.rs` does.
/// Nothing else patches those pages meanwhile (`detour`, `redirect_calls`, any other
/// `pengvin_linux::mem::patch`): `patch` takes no lock, so another one there could take the
/// protections it finds open for the ones to put back. Startup installs every hook from one
/// thread; a second `replace_all` waits for this one. Each `expected` is read before the first
/// write and the bytes put back are a copy, so it may be any slice.
pub unsafe fn replace_all(
    entries: &[Entry],
    calls: &[Call],
) -> Result<Vec<Replaced>, ReplaceError> {
    let mut placed = PLACED.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: as this function's contract.
    let plan = unsafe { checked(entries, calls, &placed) }?;

    let mut writes = Vec::with_capacity(plan.len());
    for &(name, at, expected, with, op) in &plan {
        let relay = Cell::new(None);
        let rel = match jump(at, with) {
            Some(direct) => direct,
            // SAFETY: a stub of our own, unused until the write below is in.
            None => match unsafe {
                emit_near_stub(name, at, |stub| {
                    relay.set(Some(stub));
                    Some(absolute_jump(with).to_vec())
                })
            } {
                Some(rel) => rel,
                None => {
                    give_back_relays(&writes, &[]);
                    return Err(ReplaceError::NoRoom {
                        name: name.to_owned(),
                        at,
                    });
                }
            },
        };
        let mut new = expected.to_vec();
        new[0] = op;
        new[1..5].copy_from_slice(&rel[1..]);
        new[5..].fill(INT3);
        writes.push(Write {
            name,
            at,
            old: expected.to_vec(),
            new,
            relay: relay.get(),
        });
    }

    write_all(&writes, &mut Image).map_err(|failed| failure(&writes, failed, &mut placed))?;

    placed.extend(
        writes
            .iter()
            .map(|w| (w.at..w.at + w.new.len(), w.name.to_owned())),
    );
    drop(placed);
    for w in &writes {
        tracing::trace!(
            at = format_args!("{:#x}", w.at),
            relay = format_args!("{:#x?}", w.relay),
            "replace: {} {}",
            if w.new[0] == JMP {
                "replaced"
            } else {
                "call rewritten"
            },
            w.name
        );
    }
    Ok(writes
        .iter()
        .map(|w| Replaced {
            at: w.at,
            relay: w.relay,
        })
        .collect())
}

trait Text {
    fn put(&mut self, at: usize, bytes: &[u8]) -> Result<(), PatchError>;
    fn holds(&self, at: usize, bytes: &[u8]) -> bool;
    fn protect(&mut self, parts: &[(Range<usize>, i32)]) -> Result<(), (io::Error, Left)>;
}

struct Image;

impl Text for Image {
    fn put(&mut self, at: usize, bytes: &[u8]) -> Result<(), PatchError> {
        // SAFETY: bytes compared by `replace_all`, which by contract nothing runs while they are
        // written.
        unsafe {
            pengvin_linux::mem::patch_reporting(at, bytes.len(), |b| b.copy_from_slice(bytes))
        }
    }

    fn holds(&self, at: usize, bytes: &[u8]) -> bool {
        // SAFETY: mapped code, by `replace_all`'s contract; `patch` never takes read access away.
        unsafe { std::slice::from_raw_parts(at as *const u8, bytes.len()) == bytes }
    }

    fn protect(&mut self, parts: &[(Range<usize>, i32)]) -> Result<(), (io::Error, Left)> {
        pengvin_linux::mem::reprotect(parts)
    }
}

#[derive(Debug)]
struct Failed {
    index: usize,
    source: io::Error,
    live: Vec<usize>,
    writable: Vec<Range<usize>>,
}

fn write_all(writes: &[Write], text: &mut impl Text) -> Result<(), Failed> {
    for (i, w) in writes.iter().enumerate() {
        let Err(PatchError { source, left, .. }) = text.put(w.at, &w.new) else {
            continue;
        };
        let mut failed = Failed {
            index: i,
            source,
            live: Vec::new(),
            writable: Vec::new(),
        };
        put_back(text, writes, i, &mut failed);
        give_back(text, &left, &mut failed.writable);
        for j in (0..i).rev() {
            put_back(text, writes, j, &mut failed);
        }
        failed.live.reverse();
        return Err(failed);
    }
    Ok(())
}

fn put_back(text: &mut impl Text, writes: &[Write], j: usize, failed: &mut Failed) {
    let w = &writes[j];
    if text.holds(w.at, &w.old) {
        return;
    }
    if let Err(error) = text.put(w.at, &w.old) {
        tracing::error!(name = w.name, at = format_args!("{:#x}", w.at), %error, "replace: could not put the title's code back");
        give_back(text, &error.left, &mut failed.writable);
    }
    if !text.holds(w.at, &w.old) {
        failed.live.push(j);
    }
}

fn give_back(text: &mut impl Text, left: &[(Range<usize>, i32)], writable: &mut Vec<Range<usize>>) {
    if left.is_empty() {
        return;
    }
    if let Err((error, refused)) = text.protect(left) {
        tracing::error!(%error, "replace: a page of the title's code stays writable");
        writable.extend(refused.into_iter().map(|(range, _)| range));
    }
}

fn unused_relays(writes: &[Write], live: &[usize]) -> Vec<usize> {
    writes
        .iter()
        .enumerate()
        .filter(|(j, _)| !live.contains(j))
        .filter_map(|(_, w)| w.relay)
        .collect()
}

fn give_back_relays(writes: &[Write], live: &[usize]) {
    for relay in unused_relays(writes, live)
        .into_iter()
        .filter_map(|r| std::ptr::NonNull::new(r as *mut u8))
    {
        pengvin_linux::mem::unmap_near(relay);
    }
}

fn failure(
    writes: &[Write],
    failed: Failed,
    placed: &mut Vec<(Range<usize>, String)>,
) -> ReplaceError {
    give_back_relays(writes, &failed.live);
    let live: Vec<(String, usize)> = failed
        .live
        .iter()
        .map(|&j| {
            let w = &writes[j];
            placed.push((w.at..w.at + w.new.len(), w.name.to_owned()));
            (w.name.to_owned(), w.at)
        })
        .collect();
    let w = &writes[failed.index];
    let (name, at, source) = (w.name.to_owned(), w.at, failed.source);
    if live.is_empty() && failed.writable.is_empty() {
        ReplaceError::Write { name, at, source }
    } else {
        ReplaceError::NotPutBack {
            name,
            at,
            source,
            live,
            writable: failed.writable,
        }
    }
}

/// # Safety
/// As [`replace_all`].
pub unsafe fn replace(
    name: &str,
    at: usize,
    expected: &[u8],
    with: usize,
) -> Result<Replaced, ReplaceError> {
    let entry = Entry {
        name,
        at,
        expected,
        with,
    };
    // SAFETY: as this function's contract.
    unsafe { replace_all(&[entry], &[]) }.map(|r| r[0])
}

/// # Safety
/// As [`replace_all`].
pub unsafe fn rewrite_call(
    name: &str,
    at: usize,
    expected: [u8; 5],
    with: usize,
) -> Result<Replaced, ReplaceError> {
    let call = Call {
        name,
        at,
        expected,
        with,
    };
    // SAFETY: as this function's contract.
    unsafe { replace_all(&[], &[call]) }.map(|r| r[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: [u8; 20] = [
        0x48, 0x83, 0xEC, 0x28, 0xE8, 0x05, 0, 0, 0, 0x48, 0x83, 0xC4, 0x28, 0xC3, 0xB8, 1, 0, 0,
        0, 0xC3,
    ];
    const CALLER: usize = 0;
    const SITE: usize = 4;
    const CALLEE: usize = 14;
    const CALLEE_ENTRY: &[u8] = &[0xB8, 1, 0, 0, 0];
    const CALL_BYTES: [u8; 5] = [0xE8, 0x05, 0, 0, 0];

    extern "win64" fn product(rcx: usize, rdx: usize) -> usize {
        rcx * rdx
    }

    fn ours() -> usize {
        product as *const () as usize
    }

    fn title() -> usize {
        pengvin_linux::mem::code(&CODE).unwrap().as_ptr() as usize
    }

    fn run(at: usize, rcx: usize, rdx: usize) -> usize {
        // SAFETY: code of `title`'s, which takes two arguments in the Microsoft x64 ABI.
        unsafe {
            std::mem::transmute::<usize, extern "win64" fn(usize, usize) -> usize>(at)(rcx, rdx)
        }
    }

    fn bytes(at: usize, len: usize) -> &'static [u8] {
        // SAFETY: a page of `title`'s, mapped for the process.
        unsafe { std::slice::from_raw_parts(at as *const u8, len) }
    }

    fn perms(at: usize) -> String {
        std::fs::read_to_string("/proc/self/maps")
            .unwrap()
            .lines()
            .find_map(|line| {
                let mut fields = line.split_whitespace();
                let (lo, hi) = fields.next()?.split_once('-')?;
                let lo = usize::from_str_radix(lo, 16).ok()?;
                let hi = usize::from_str_radix(hi, 16).ok()?;
                (lo..hi)
                    .contains(&at)
                    .then(|| fields.next().unwrap().to_owned())
            })
            .unwrap()
    }

    #[test]
    fn a_replaced_function_is_never_run_and_every_call_returns_ours() {
        let at = title();
        assert_eq!((run(at + CALLER, 6, 7), run(at + CALLEE, 6, 7)), (1, 1));
        // SAFETY: the callee's whole first instruction, which nothing runs now.
        let replaced = unsafe { replace("callee", at + CALLEE, CALLEE_ENTRY, ours()) }.unwrap();
        assert_eq!(run(at + CALLEE, 6, 7), 42, "called at its entry");
        assert_eq!(run(at + CALLER, 6, 7), 42, "called by the title's caller");
        let relay = replaced.relay.expect("ours out of reach of the entry");
        assert_eq!(bytes(at + CALLEE, 5), jump(at + CALLEE, relay).unwrap());
        assert_eq!(bytes(relay, 14), absolute_jump(ours()));
        assert_eq!(
            perms(at),
            "r-xp",
            "the title's page is read and execute again"
        );
        assert_eq!(perms(relay), "r-xp");
    }

    #[test]
    fn ours_within_reach_is_jumped_to_directly_and_int3_covers_the_rest() {
        let at = title();
        let product = crate::near::place_near(
            "test",
            at + CALLEE,
            &[0x48, 0x89, 0xC8, 0x48, 0x0F, 0xAF, 0xC2, 0xC3],
        )
        .unwrap();
        // SAFETY: the callee's two whole instructions, which nothing runs now.
        let replaced = unsafe { replace("callee", at + CALLEE, &CODE[CALLEE..], product) }.unwrap();
        assert_eq!(replaced.relay, None);
        let mut written = jump(at + CALLEE, product).unwrap().to_vec();
        written.push(INT3);
        assert_eq!(bytes(at + CALLEE, 6), written);
        assert_eq!(run(at + CALLER, 6, 7), 42);
    }

    #[test]
    fn a_rewritten_call_calls_ours_and_the_function_stays_as_it_was() {
        let at = title();
        // SAFETY: the caller's direct call, which nothing runs now.
        let rewritten = unsafe { rewrite_call("caller", at + SITE, CALL_BYTES, ours()) }.unwrap();
        assert_eq!(run(at + CALLER, 6, 7), 42);
        assert_eq!(run(at + CALLEE, 6, 7), 1, "the callee itself is untouched");
        let mut call = jump(at + SITE, rewritten.relay.unwrap()).unwrap();
        call[0] = CALL;
        assert_eq!(bytes(at + SITE, 5), call);
        assert_eq!(perms(at), "r-xp");
    }

    #[test]
    fn a_call_of_other_bytes_is_refused_and_writes_nothing() {
        let at = title();
        let other = [0xE8, 0x06, 0, 0, 0];
        // SAFETY: refused before anything is written.
        let refused = unsafe { rewrite_call("caller", at + SITE, other, ours()) };
        let Err(ReplaceError::OtherCode { name, at: site, expected, found }) = &refused else {
            panic!("{refused:?}")
        };
        assert_eq!((name.as_str(), *site), ("caller", at + SITE));
        assert_eq!((&expected[..], &found[..]), (&other[..], &CALL_BYTES[..]));
        // SAFETY: as above.
        let not_a_call =
            unsafe { rewrite_call("caller", at, [0x48, 0x83, 0xEC, 0x28, 0xE8], ours()) };
        assert!(matches!(not_a_call, Err(ReplaceError::NotACall { .. })));
        assert_eq!(bytes(at, CODE.len()), CODE);
    }

    #[test]
    fn a_group_with_one_mismatch_anywhere_writes_nothing() {
        let (a, b, c) = (title(), title(), title());
        let entry = |name, at| Entry {
            name,
            at: at + CALLEE,
            expected: CALLEE_ENTRY,
            with: ours(),
        };
        let other = [0xB8, 2, 0, 0, 0];
        let entries = [
            entry("a", a),
            Entry {
                expected: &other,
                ..entry("b", b)
            },
            entry("c", c),
        ];
        let call = Call {
            name: "a.site",
            at: a + SITE,
            expected: CALL_BYTES,
            with: ours(),
        };
        // SAFETY: refused before anything is written.
        let refused = unsafe { replace_all(&entries, &[call]) };
        let Err(ReplaceError::OtherCode { name, at, .. }) = &refused else {
            panic!("{refused:?}")
        };
        assert_eq!((name.as_str(), *at), ("b", b + CALLEE));
        for page in [a, b, c] {
            assert_eq!(bytes(page, CODE.len()), CODE);
            assert_eq!(perms(page), "r-xp");
        }
        let entries = [entry("a", a), entry("b", b), entry("c", c)];
        // SAFETY: the bytes of each page, which nothing runs now.
        let replaced = unsafe { replace_all(&entries, &[call]) }.unwrap();
        assert_eq!(replaced.len(), 4);
        assert_eq!([a, b, c].map(|p| run(p + CALLEE, 6, 7)), [42; 3]);
        let mut rewritten = jump(a + SITE, replaced[3].relay.unwrap()).unwrap();
        rewritten[0] = CALL;
        assert_eq!(bytes(a + SITE, 5), rewritten);
    }

    #[test]
    fn a_second_replacement_and_an_overlap_in_a_group_are_refused() {
        let at = title();
        // SAFETY: the callee's whole first instruction, which nothing runs now.
        unsafe { replace("callee", at + CALLEE, CALLEE_ENTRY, ours()) }.unwrap();
        let written = bytes(at, CODE.len()).to_vec();
        // SAFETY: refused before anything is written.
        let again = unsafe { replace("again", at + CALLEE, CALLEE_ENTRY, ours()) };
        assert!(
            matches!(&again, Err(ReplaceError::Overlap { other, .. }) if other == "callee"),
            "{again:?}"
        );
        assert_eq!(bytes(at, CODE.len()), written);

        let at = title();
        let caller = Entry {
            name: "caller",
            at,
            expected: &CODE[..9],
            with: ours(),
        };
        let site = Call {
            name: "site",
            at: at + SITE,
            expected: CALL_BYTES,
            with: ours(),
        };
        // SAFETY: refused before anything is written.
        let both = unsafe { replace_all(&[caller], &[site]) };
        assert!(
            matches!(&both, Err(ReplaceError::Overlap { name, other, .. }) if name == "site" && other == "caller"),
            "{both:?}"
        );
        assert_eq!(bytes(at, CODE.len()), CODE);
    }

    #[test]
    fn a_check_refuses_what_the_group_would_and_writes_nothing() {
        let (a, b) = (title(), title());
        let entry = |name, at| Entry {
            name,
            at: at + CALLEE,
            expected: CALLEE_ENTRY,
            with: ours(),
        };
        let call = Call {
            name: "a.site",
            at: a + SITE,
            expected: CALL_BYTES,
            with: ours(),
        };
        let other = [0xB8, 2, 0, 0, 0];
        let mismatch = Entry {
            expected: &other,
            ..entry("b", b)
        };
        // SAFETY: nothing is written.
        let refused = unsafe { check_all(&[entry("a", a), mismatch], &[call]) };
        assert!(
            matches!(&refused, Err(ReplaceError::OtherCode { name, .. }) if name == "b"),
            "{refused:?}"
        );
        let inside = Call {
            name: "inside",
            at: a + CALLEE,
            expected: CALL_BYTES,
            with: ours(),
        };
        // SAFETY: as above.
        let overlap = unsafe { check_all(&[entry("a", a)], &[inside]) };
        assert!(
            matches!(&overlap, Err(ReplaceError::Overlap { name, other, .. }) if name == "inside" && other == "a"),
            "{overlap:?}"
        );
        let group = [entry("a", a), entry("b", b)];
        // SAFETY: as above.
        unsafe { check_all(&group, &[call]) }.unwrap();
        for page in [a, b] {
            assert_eq!(bytes(page, CODE.len()), CODE);
            assert_eq!(perms(page), "r-xp");
        }
        // SAFETY: the bytes of each page, which nothing runs now.
        unsafe { replace_all(&group, &[call]) }.unwrap();
        // SAFETY: nothing is written.
        let again = unsafe { check_all(&[entry("again", a)], &[]) };
        assert!(
            matches!(&again, Err(ReplaceError::Overlap { other, .. }) if other == "a"),
            "{again:?}"
        );
    }

    #[derive(Clone, Copy)]
    enum Put {
        Refused,
        LeavesWritable,
    }

    const ONE_PAGE: Range<usize> = 0..0x1000;
    const READ_EXECUTE: i32 = libc::PROT_READ | libc::PROT_EXEC;

    struct Memory {
        bytes: Vec<u8>,
        rules: Vec<(usize, bool, Put)>,
        puts: usize,
        stays_open: bool,
        protected: Left,
    }

    const OLD: [[u8; 5]; 3] = [[1; 5], [2; 5], [3; 5]];

    fn three() -> Vec<Write<'static>> {
        ["a", "b", "c"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| Write {
                name,
                at: i * 8,
                old: OLD[i].to_vec(),
                new: vec![JMP; 5],
                relay: None,
            })
            .collect()
    }

    impl Memory {
        fn new(rules: Vec<(usize, bool, Put)>) -> Self {
            let mut bytes = vec![0; 32];
            for (i, old) in OLD.iter().enumerate() {
                bytes[i * 8..i * 8 + 5].copy_from_slice(old);
            }
            Self {
                bytes,
                rules,
                puts: 0,
                stays_open: false,
                protected: Vec::new(),
            }
        }
    }

    impl Text for Memory {
        fn put(&mut self, at: usize, bytes: &[u8]) -> Result<(), PatchError> {
            self.puts += 1;
            let jump = bytes[0] == JMP;
            let rule = self.rules.iter().find(|r| (r.0, r.1) == (at, jump));
            if let Some((_, _, Put::Refused)) = rule {
                return Err(PatchError {
                    source: io::Error::other("refused"),
                    written: false,
                    left: Vec::new(),
                });
            }
            self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
            match rule {
                Some((_, _, Put::LeavesWritable)) => Err(PatchError {
                    source: io::Error::other("refused"),
                    written: true,
                    left: vec![(ONE_PAGE, READ_EXECUTE)],
                }),
                _ => Ok(()),
            }
        }

        fn holds(&self, at: usize, bytes: &[u8]) -> bool {
            self.bytes[at..at + bytes.len()] == *bytes
        }

        fn protect(&mut self, parts: &[(Range<usize>, i32)]) -> Result<(), (io::Error, Left)> {
            if self.stays_open {
                return Err((io::Error::other("refused"), parts.to_vec()));
            }
            self.protected.extend_from_slice(parts);
            Ok(())
        }
    }

    #[test]
    fn a_failed_write_puts_back_every_write_before_it_and_its_own() {
        let writes = three();
        let mut memory = Memory::new(vec![(16, true, Put::LeavesWritable)]);
        let before = memory.bytes.clone();
        let failed = write_all(&writes, &mut memory);
        assert_eq!(failed.map_err(|f| (f.index, f.live)), Err((2, vec![])));
        assert_eq!(memory.bytes, before);
        assert_eq!(memory.puts, 6, "three writes, three put back");
    }

    #[test]
    fn a_write_that_cannot_be_put_back_is_named_and_stays_placed() {
        let writes = three();
        let mut memory = Memory::new(vec![(16, true, Put::Refused), (8, false, Put::Refused)]);
        let failed = write_all(&writes, &mut memory).unwrap_err();
        assert_eq!((failed.index, &failed.live), (2, &vec![1]));
        assert_eq!(&memory.bytes[8..13], [JMP; 5], "b's jump is still in");
        let mut placed = Vec::new();
        let error = failure(&writes, failed, &mut placed);
        let ReplaceError::NotPutBack { name, at, live, writable, .. } = &error else {
            panic!("{error:?}")
        };
        assert_eq!((name.as_str(), *at), ("c", 16));
        assert_eq!(live, &[("b".to_owned(), 8)]);
        assert!(writable.is_empty(), "{writable:?}");
        assert_eq!(placed, [(8..13, "b".to_owned())], "b is live: remembered");
    }

    #[test]
    fn a_write_refused_before_its_bytes_went_in_is_not_put_back() {
        let writes = three();
        let mut memory = Memory::new(vec![(16, true, Put::Refused), (16, false, Put::Refused)]);
        let before = memory.bytes.clone();
        let failed = write_all(&writes, &mut memory).unwrap_err();
        assert_eq!(
            (failed.index, &failed.live),
            (2, &vec![]),
            "c was never written"
        );
        assert_eq!(memory.bytes, before);
        assert_eq!(memory.puts, 5, "three writes, a and b put back");
        let error = failure(&writes, failed, &mut Vec::new());
        assert!(matches!(error, ReplaceError::Write { .. }), "{error}");
    }

    #[test]
    fn a_page_left_writable_is_given_its_protection_back() {
        let writes = three();
        let mut memory = Memory::new(vec![
            (16, true, Put::LeavesWritable),
            (8, false, Put::LeavesWritable),
        ]);
        let before = memory.bytes.clone();
        let failed = write_all(&writes, &mut memory).unwrap_err();
        assert_eq!(memory.bytes, before);
        assert_eq!(
            memory.protected,
            [(ONE_PAGE, READ_EXECUTE), (ONE_PAGE, READ_EXECUTE)],
            "c's page and b's"
        );
        assert_eq!((&failed.live, &failed.writable), (&vec![], &vec![]));
        let error = failure(&writes, failed, &mut Vec::new());
        assert!(matches!(error, ReplaceError::Write { .. }), "{error}");
    }

    #[test]
    fn a_page_that_cannot_be_closed_again_is_named() {
        let writes = three();
        let mut memory = Memory::new(vec![(16, true, Put::LeavesWritable)]);
        memory.stays_open = true;
        let failed = write_all(&writes, &mut memory).unwrap_err();
        assert_eq!((&failed.live, &failed.writable), (&vec![], &vec![ONE_PAGE]));
        let mut placed = Vec::new();
        let error = failure(&writes, failed, &mut placed);
        let ReplaceError::NotPutBack { name, at, live, writable, .. } = &error else {
            panic!("{error:?}")
        };
        assert_eq!((name.as_str(), *at), ("c", 16));
        assert_eq!(live, &[]);
        assert_eq!(writable, &[ONE_PAGE]);
        assert_eq!(placed, [], "nothing of the group is live");
    }

    struct Leaving(usize);

    impl Text for Leaving {
        fn put(&mut self, at: usize, bytes: &[u8]) -> Result<(), PatchError> {
            Image.put(at, bytes)?;
            if at != self.0 || bytes[0] != JMP {
                return Ok(());
            }
            let page = pengvin_linux::mem::page_size();
            let start = at & !(page - 1);
            // SAFETY: a page of `title`'s.
            let opened = unsafe {
                libc::mprotect(
                    start as *mut libc::c_void,
                    page,
                    READ_EXECUTE | libc::PROT_WRITE,
                )
            };
            assert_eq!(opened, 0);
            Err(PatchError {
                source: io::Error::other("refused"),
                written: true,
                left: vec![(start..start + page, READ_EXECUTE)],
            })
        }

        fn holds(&self, at: usize, bytes: &[u8]) -> bool {
            Image.holds(at, bytes)
        }

        fn protect(&mut self, parts: &[(Range<usize>, i32)]) -> Result<(), (io::Error, Left)> {
            Image.protect(parts)
        }
    }

    #[test]
    fn a_page_of_the_title_left_writable_is_read_and_execute_again() {
        let (a, b) = (title(), title());
        let writes: Vec<Write> = [("a", a), ("b", b)]
            .into_iter()
            .map(|(name, page)| Write {
                name,
                at: page + CALLEE,
                old: CALLEE_ENTRY.to_vec(),
                new: vec![JMP, 0, 0, 0, 0],
                relay: None,
            })
            .collect();
        let failed = write_all(&writes, &mut Leaving(b + CALLEE)).unwrap_err();
        assert_eq!(
            (failed.index, &failed.live, &failed.writable),
            (1, &vec![], &vec![])
        );
        for page in [a, b] {
            assert_eq!(bytes(page, CODE.len()), CODE);
            assert_eq!(perms(page), "r-xp", "{page:#x}");
        }
    }

    fn never_writable() -> usize {
        use std::os::fd::AsRawFd;
        let exe = std::fs::File::open("/proc/self/exe").unwrap();
        // SAFETY: a fresh mapping of a file of ours, read only.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                pengvin_linux::mem::page_size(),
                libc::PROT_READ,
                libc::MAP_SHARED,
                exe.as_raw_fd(),
                0,
            )
        };
        assert_ne!(at, libc::MAP_FAILED);
        at as usize
    }

    #[test]
    fn a_group_whose_write_is_refused_before_it_goes_in_is_put_back_and_says_so() {
        let at = title();
        let refusing = never_writable();
        let first = bytes(refusing, 5);
        let entries = [
            Entry {
                name: "callee",
                at: at + CALLEE,
                expected: CALLEE_ENTRY,
                with: ours(),
            },
            Entry {
                name: "refusing",
                at: refusing,
                expected: first,
                with: ours(),
            },
        ];
        // SAFETY: the callee's whole first instruction, which nothing runs now; the other page
        // is refused before anything goes in.
        let refused = unsafe { replace_all(&entries, &[]) };
        let Err(ReplaceError::Write { name, source, .. }) = &refused else {
            panic!("{refused:?}")
        };
        assert_eq!(
            (name.as_str(), source.raw_os_error()),
            ("refusing", Some(libc::EACCES))
        );
        assert_eq!(bytes(at, CODE.len()), CODE);
        assert_eq!(perms(at), "r-xp");
        // SAFETY: as above.
        unsafe { replace("callee", at + CALLEE, CALLEE_ENTRY, ours()) }.unwrap();
    }

    struct Panicking;

    impl tracing::Subscriber for Panicking {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, _: &tracing::Event<'_>) {
            panic!("the subscriber panics");
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn a_subscriber_that_panics_leaves_the_whole_group_remembered() {
        let (a, b) = (title(), title());
        let entries = [("a", a), ("b", b)].map(|(name, page)| Entry {
            name,
            at: page + CALLEE,
            expected: CALLEE_ENTRY,
            with: ours(),
        });
        // With one dispatcher of a scope alive, `tracing` asks only the default of the thread that
        // first meets a callsite whether it is wanted, and another test's thread (no subscriber)
        // may meet the trace in `replace_all` first. With two, it asks every live one.
        let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let panicked = std::panic::catch_unwind(|| {
            tracing::subscriber::with_default(Panicking, || {
                // SAFETY: the callee's whole first instruction of each page, which nothing runs.
                unsafe { replace_all(&entries, &[]) }
            })
        });
        assert!(panicked.is_err(), "the trace of the first write panics");
        for page in [a, b] {
            // SAFETY: refused before anything is written.
            let again = unsafe { replace("again", page + CALLEE, CALLEE_ENTRY, ours()) };
            assert!(
                matches!(&again, Err(ReplaceError::Overlap { .. })),
                "{page:#x}: {again:?}"
            );
        }
    }

    #[test]
    fn a_failed_group_gives_back_every_relay_but_those_of_writes_still_in() {
        // Which relays go back is decided as data: whether an address is still mapped cannot be
        // asked here, since another test's stub may take a page the moment it is given back.
        let mut writes = three();
        for (w, relay) in writes.iter_mut().zip([0x1000, 0x2000, 0x3000]) {
            w.relay = Some(relay);
        }
        assert_eq!(unused_relays(&writes, &[1]), [0x1000, 0x3000]);
        assert_eq!(unused_relays(&writes, &[]), [0x1000, 0x2000, 0x3000]);
        writes[0].relay = None;
        assert_eq!(unused_relays(&writes, &[2]), [0x2000]);
    }

    #[test]
    fn a_relay_given_back_is_unmapped() {
        let at = title();
        let relay = Cell::new(0);
        // SAFETY: a stub of our own, which nothing jumps to.
        unsafe {
            emit_near_stub("test", at + CALLEE, |stub| {
                relay.set(stub);
                Some(absolute_jump(ours()).to_vec())
            })
        }
        .unwrap();
        let mut writes = three();
        writes[0].relay = Some(relay.get());
        writes[1].relay = None;
        writes[2].relay = None;
        give_back_relays(&writes, &[0]);
        assert!(pengvin_linux::mem::query(relay.get()).is_some());
        give_back_relays(&writes, &[]);
    }

    #[test]
    fn bytes_past_the_end_of_the_address_space_are_refused() {
        let at = usize::MAX - 2;
        // SAFETY: refused before anything is read.
        let entry = unsafe { replace("end", at, CALLEE_ENTRY, ours()) };
        assert!(
            matches!(entry, Err(ReplaceError::PastTheEnd { at: a, len: 5, .. }) if a == at),
            "{entry:?}"
        );
        // SAFETY: as above.
        let call = unsafe { rewrite_call("end", at, CALL_BYTES, ours()) };
        assert!(
            matches!(call, Err(ReplaceError::PastTheEnd { .. })),
            "{call:?}"
        );
    }

    #[test]
    fn a_short_entry_is_refused() {
        let at = title();
        // SAFETY: refused before anything is read.
        let short = unsafe { replace("callee", at + CALLEE, &CODE[CALLEE..CALLEE + 4], ours()) };
        assert!(matches!(short, Err(ReplaceError::Length { len: 4, .. })));
    }
}
