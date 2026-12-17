use std::io;
use std::sync::Mutex;

use pengvin_pe::{ImageInfo, ImportSymbol};

use crate::x86_decode::{Flow, decode_insn};

const EXECUTE: u32 = 0x2000_0000;
const CALL: usize = 6;
const STUB: usize = 32;
const KEPT_ACROSS_CALLS: [u8; 8] = [3, 5, 6, 7, 12, 13, 14, 15];

static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn pace(file: &str) {
    let file = file.to_ascii_lowercase();
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    if !asked.contains(&file) {
        asked.push(file);
    }
}

pub(crate) unsafe fn pace_if_asked(file: &str, base: usize, info: &ImageInfo) {
    let file = file.to_ascii_lowercase();
    if !ASKED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&file)
    {
        return;
    }
    match unsafe { pace_image(base, info) } {
        Ok(0) => tracing::warn!(
            dll = %file,
            "counter polls: no loop waiting on QueryPerformanceCounter matched; any it has still spins"
        ),
        Ok(polls) => tracing::info!(
            dll = %file,
            polls,
            "counter polls: its loops waiting on QueryPerformanceCounter sleep until just before their moment"
        ),
        Err(error) => tracing::warn!(
            dll = %file,
            %error,
            "counter polls: its loops waiting on QueryPerformanceCounter could not be paced and still spin"
        ),
    }
}

struct Poll {
    call: usize,
    until: u8,
}

unsafe fn pace_image(base: usize, info: &ImageInfo) -> io::Result<usize> {
    let slots: Vec<usize> = info
        .imports
        .iter()
        .flat_map(|m| &m.entries)
        .filter(|e| {
            matches!(&e.symbol, ImportSymbol::Name { name, .. } if name == "QueryPerformanceCounter")
        })
        .map(|e| base + e.iat_slot_rva as usize)
        .collect();
    if slots.is_empty() {
        return Ok(0);
    }
    let image = info.size_of_image as usize;
    let mut polls = Vec::new();
    for section in info
        .sections
        .iter()
        .filter(|s| s.characteristics & EXECUTE != 0)
    {
        let start = section.rva as usize;
        let end = (start + section.virtual_size.min(section.file_size) as usize).min(image);
        if start >= end {
            continue;
        }
        let code = unsafe { std::slice::from_raw_parts((base + start) as *const u8, end - start) };
        polls.extend(polls_in(code, base + start, &slots));
    }
    unsafe { redirect(&polls) }
}

fn polls_in<'a>(code: &'a [u8], at: usize, slots: &'a [usize]) -> impl Iterator<Item = Poll> + 'a {
    (0..code.len()).filter_map(move |i| poll_at(code, at, i, slots))
}

unsafe fn redirect(polls: &[Poll]) -> io::Result<usize> {
    let (Some(first), Some(last)) = (polls.first(), polls.last()) else {
        return Ok(0);
    };
    let until = pengvin_probe::wrap(
        pengvin_probe::Boundary::Library,
        "kernel32.QueryPerformanceCounter, paced",
        pengvin_win32::time::paced_counter(),
    );
    let stubs: Vec<u8> = polls.iter().flat_map(|p| stub(p.until, until)).collect();
    let place = crate::near::place_near_reaching(
        "a paced wait on QueryPerformanceCounter",
        first.call..last.call + CALL,
        &stubs,
    )
    .ok_or_else(|| io::Error::other("no room near the image for the paced waits' stubs"))?;
    for (k, poll) in polls.iter().enumerate() {
        let mut call = [0x90; CALL];
        call[..5].copy_from_slice(
            &crate::near::jump(poll.call, place + k * STUB)
                .ok_or_else(|| io::Error::other("a paced wait's stub is out of a call's reach"))?,
        );
        call[0] = 0xe8;
        unsafe { pengvin_linux::mem::patch(poll.call, CALL, |b| b.copy_from_slice(&call)) }?;
    }
    Ok(polls.len())
}

fn poll_at(code: &[u8], at: usize, i: usize, slots: &[usize]) -> Option<Poll> {
    if code.get(i..i + 2)? != [0xff, 0x15] {
        return None;
    }
    let call = decode_insn(&code[i..], (at + i) as u64)?;
    let slot = call.ip_rel_memory_address((at + i) as u64) as usize;
    if call.len != CALL || !slots.contains(&slot) {
        return None;
    }
    let c = i + CALL;
    let &[rex, op, modrm] = code.get(c..c + 3)? else {
        return None;
    };
    let loops_while = match op {
        0x39 => 0x7c,
        0x3b => 0x7f,
        _ => return None,
    };
    let until = ((rex & 4) << 1) | ((modrm >> 3) & 7);
    if rex & 0xf8 != 0x48 || !KEPT_ACROSS_CALLS.contains(&until) {
        return None;
    }
    let compare = decode_insn(&code[c..], (at + c) as u64)?;
    if !compare.has_memory || compare.is_ip_rel {
        return None;
    }
    let mut lea = vec![0x48 | (rex & 3), 0x8d, (modrm & 0xc7) | 0x08];
    lea.extend_from_slice(code.get(c + 3..c + compare.len)?);
    let start = i.checked_sub(lea.len())?;
    if code[start..i] != lea[..] {
        return None;
    }
    let j = c + compare.len;
    let branch = decode_insn(code.get(j..)?, (at + j) as u64)?;
    let condition = match code.get(j..j + 2)? {
        [0x0f, second] => second.wrapping_sub(0x10),
        [first, _] => *first,
        _ => return None,
    };
    (branch.flow == Flow::ConditionalBranch
        && condition == loops_while
        && branch.branch_target == (at + start) as u64)
        .then_some(Poll {
            call: at + i,
            until,
        })
}

fn stub(until: u8, to: usize) -> [u8; STUB] {
    let mut stub = [0xcc; STUB];
    stub[..3].copy_from_slice(&[
        0x48 | ((until >> 3) << 2),
        0x89,
        0xc0 | ((until & 7) << 3) | 2,
    ]);
    stub[3..9].copy_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
    stub[9..17].copy_from_slice(&(to as u64).to_le_bytes());
    stub
}
