use std::collections::HashMap;
use std::fmt::Write;

use serde_json::{Value, json};

use super::query::{self, Filter};
use super::text::{ms, percent, percentile};
use super::{Recording, What};
use crate::schema::{SWITCH_IN, SWITCH_PREEMPTED};

pub struct Ask<'a> {
    pub frames: Option<(u64, u64)>,
    pub thread: Option<&'a str>,
    pub filters: &'a [Filter],
    pub limit: usize,
    pub json: bool,
}

macro_rules! syscalls {
    ($($name:ident)*) => {
        const SYSCALLS: &[(i64, &str)] = &[$((libc::$name, stringify!($name)),)*];
    };
}

syscalls!(
    SYS_read SYS_write SYS_open SYS_close SYS_stat SYS_fstat SYS_lstat SYS_poll SYS_lseek SYS_mmap SYS_mprotect SYS_munmap SYS_brk
    SYS_rt_sigaction SYS_rt_sigprocmask SYS_rt_sigreturn SYS_ioctl SYS_pread64 SYS_pwrite64 SYS_readv SYS_writev SYS_access SYS_pipe
    SYS_select SYS_sched_yield SYS_mremap SYS_msync SYS_mincore SYS_madvise SYS_dup SYS_dup2 SYS_nanosleep SYS_getpid SYS_sendto
    SYS_recvfrom SYS_sendmsg SYS_recvmsg SYS_clone SYS_fork SYS_execve SYS_exit SYS_wait4 SYS_kill SYS_uname SYS_fcntl SYS_flock
    SYS_fsync SYS_fdatasync SYS_ftruncate SYS_getdents SYS_getcwd SYS_rename SYS_mkdir SYS_unlink SYS_readlink SYS_gettimeofday
    SYS_getrusage SYS_sysinfo SYS_getuid SYS_gettid SYS_readahead SYS_tkill SYS_time SYS_futex SYS_sched_setaffinity
    SYS_sched_getaffinity SYS_getdents64 SYS_set_tid_address SYS_clock_gettime SYS_clock_getres SYS_clock_nanosleep SYS_exit_group
    SYS_epoll_wait SYS_epoll_ctl SYS_tgkill SYS_waitid SYS_inotify_add_watch SYS_openat SYS_mkdirat SYS_newfstatat SYS_unlinkat
    SYS_renameat SYS_readlinkat SYS_faccessat SYS_pselect6 SYS_ppoll SYS_splice SYS_tee SYS_sync_file_range SYS_vmsplice
    SYS_epoll_pwait SYS_signalfd SYS_timerfd_create SYS_eventfd SYS_fallocate SYS_timerfd_settime SYS_timerfd_gettime SYS_accept4
    SYS_eventfd2 SYS_epoll_create1 SYS_dup3 SYS_pipe2 SYS_preadv SYS_pwritev SYS_recvmmsg SYS_prlimit64 SYS_sendmmsg SYS_getcpu
    SYS_process_vm_readv SYS_process_vm_writev SYS_sched_setattr SYS_sched_getattr SYS_renameat2 SYS_getrandom SYS_memfd_create
    SYS_membarrier SYS_copy_file_range SYS_preadv2 SYS_pwritev2 SYS_statx SYS_io_uring_enter SYS_io_uring_register SYS_pidfd_open
    SYS_close_range SYS_openat2 SYS_epoll_pwait2 SYS_futex_waitv SYS_rseq SYS_io_uring_setup SYS_io_submit SYS_io_getevents
);

pub fn syscall_name(number: u64) -> String {
    SYSCALLS
        .iter()
        .find(|(known, _)| *known as u64 == number)
        .map_or_else(|| format!("syscall {number}"), |(_, name)| name.trim_start_matches("SYS_").to_owned())
}

const DRM: &[(u64, &str)] = &[
    (0x00, "DRM_VERSION"),
    (0x0c, "DRM_GET_CAP"),
    (0x09, "DRM_GEM_CLOSE"),
    (0x2d, "DRM_PRIME_HANDLE_TO_FD"),
    (0x2e, "DRM_PRIME_FD_TO_HANDLE"),
    (0xbf, "DRM_SYNCOBJ_CREATE"),
    (0xc0, "DRM_SYNCOBJ_DESTROY"),
    (0xc1, "DRM_SYNCOBJ_HANDLE_TO_FD"),
    (0xc2, "DRM_SYNCOBJ_FD_TO_HANDLE"),
    (0xc3, "DRM_SYNCOBJ_WAIT"),
    (0xc4, "DRM_SYNCOBJ_RESET"),
    (0xc5, "DRM_SYNCOBJ_SIGNAL"),
    (0xca, "DRM_SYNCOBJ_TIMELINE_WAIT"),
    (0xcb, "DRM_SYNCOBJ_QUERY"),
    (0xcc, "DRM_SYNCOBJ_TRANSFER"),
    (0xcd, "DRM_SYNCOBJ_TIMELINE_SIGNAL"),
    (0xcf, "DRM_SYNCOBJ_EVENTFD"),
    (0x40, "AMDGPU_GEM_CREATE"),
    (0x41, "AMDGPU_GEM_MMAP"),
    (0x42, "AMDGPU_CTX"),
    (0x43, "AMDGPU_BO_LIST"),
    (0x44, "AMDGPU_CS"),
    (0x45, "AMDGPU_INFO"),
    (0x46, "AMDGPU_GEM_METADATA"),
    (0x47, "AMDGPU_GEM_WAIT_IDLE"),
    (0x48, "AMDGPU_GEM_VA"),
    (0x49, "AMDGPU_WAIT_CS"),
    (0x50, "AMDGPU_GEM_OP"),
    (0x51, "AMDGPU_GEM_USERPTR"),
    (0x52, "AMDGPU_WAIT_FENCES"),
    (0x53, "AMDGPU_VM"),
    (0x54, "AMDGPU_FENCE_TO_HANDLE"),
    (0x55, "AMDGPU_SCHED"),
];

pub fn ioctl_name(request: u64) -> String {
    let (kind, number) = ((request >> 8) & 0xff, request & 0xff);
    let found = match kind as u8 {
        b'd' => DRM.iter().find(|(known, _)| *known == number).map(|(_, name)| *name),
        b'b' => match number {
            0 => Some("DMA_BUF_SYNC"),
            2 => Some("DMA_BUF_EXPORT_SYNC_FILE"),
            3 => Some("DMA_BUF_IMPORT_SYNC_FILE"),
            _ => None,
        },
        b'>' => match number {
            3 => Some("SYNC_FILE_MERGE"),
            4 => Some("SYNC_FILE_INFO"),
            _ => None,
        },
        _ => None,
    };
    found.map_or_else(|| format!("{:?} {number:#x}", char::from(kind as u8)), str::to_owned)
}

fn call_label(number: u64, ioctl: u64) -> String {
    let name = syscall_name(number);
    if ioctl != 0 && name == "ioctl" { format!("ioctl {}", ioctl_name(ioctl)) } else { name }
}

fn column<'a>(recording: &Recording, table: &str, rows: &'a super::facts::Rows, name: &str) -> &'a [u64] {
    recording.facts.get(table).and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[], Vec::as_slice)
}

#[derive(Default)]
struct Called {
    count: u64,
    took: u64,
    slow: Vec<u64>,
    threads: HashMap<u32, u64>,
}

fn frames_between(recording: &Recording, from: u64, to: u64) -> u64 {
    recording.frames_in(from, to).len().max(1) as u64
}

fn top(threads: &HashMap<u32, u64>, total: u64, name: &dyn Fn(u32) -> String, most: usize) -> String {
    let mut sorted: Vec<(u32, u64)> = threads.iter().map(|(&who, &took)| (who, took)).collect();
    sorted.sort_by_key(|&(who, took)| (std::cmp::Reverse(took), who));
    let mut parts: Vec<String> = sorted.iter().take(most).map(|&(who, took)| format!("{} {}", name(who), percent(took, total))).collect();
    if sorted.len() > most {
        parts.push(format!("{} more", sorted.len() - most));
    }
    parts.join(", ")
}

/// Reads an event's field by name.
type Field<'a> = dyn Fn(&str) -> Option<String> + 'a;

fn filter<'a>(recording: &'a Recording, ask: &'a Ask<'_>) -> Result<impl Fn(u32, &Field<'_>) -> Result<bool, String> + 'a, String> {
    let mask = recording.streams(ask.thread)?;
    Ok(move |stream: u32, get: &Field<'_>| {
        if !mask.as_ref().is_none_or(|mask| mask.get(stream as usize).copied().unwrap_or(false)) {
            return Ok(false);
        }
        if ask.filters.is_empty() {
            return Ok(true);
        }
        let thread = recording.named(stream);
        query::holds(ask.filters, &|field| if field == "thread" { Some(thread.clone()) } else { get(field) })
    })
}

pub(crate) fn syscall_time(recording: &Recording, from: u64, to: u64, wanted: &dyn Fn(u32) -> bool) -> HashMap<String, u64> {
    let mut out: HashMap<String, u64> = HashMap::new();
    let totals = recording.table("syscall totals", from, to).unwrap_or_default();
    let (numbers, ioctls, tooks) = (
        column(recording, "syscall totals", &totals, "number"),
        column(recording, "syscall totals", &totals, "ioctl"),
        column(recording, "syscall totals", &totals, "took"),
    );
    for i in 0..totals.len() {
        if wanted(totals.stream[i]) {
            *out.entry(call_label(numbers[i], ioctls[i])).or_default() += tooks[i];
        }
    }
    out
}

pub fn syscalls(recording: &Recording, ask: &Ask<'_>) -> Result<String, String> {
    let (from, to) = recording.window(ask.frames)?;
    let keep = filter(recording, ask)?;
    let mut called: HashMap<String, Called> = HashMap::new();
    let fields = |label: &str, took: Option<u64>| {
        let label = label.to_owned();
        move |field: &str| -> Option<String> {
            Some(match field {
                "syscall" => label.clone(),
                "ms" => took.map_or_else(String::new, |took| format!("{}", took as f64 / 1e6)),
                _ => return None,
            })
        }
    };
    let totals = recording.table("syscall totals", from, to).unwrap_or_default();
    let (numbers, ioctls, counts, tooks) = (
        column(recording, "syscall totals", &totals, "number"),
        column(recording, "syscall totals", &totals, "ioctl"),
        column(recording, "syscall totals", &totals, "count"),
        column(recording, "syscall totals", &totals, "took"),
    );
    for i in 0..totals.len() {
        let label = call_label(numbers[i], ioctls[i]);
        if !keep(totals.stream[i], &fields(&label, None))? {
            continue;
        }
        let row = called.entry(label).or_default();
        row.count += counts[i];
        row.took += tooks[i];
        *row.threads.entry(totals.stream[i]).or_default() += tooks[i];
    }
    let whole = !totals.is_empty();
    let slow = recording.table("syscalls", from, to).unwrap_or_default();
    let (numbers, ioctls, tooks) = (
        column(recording, "syscalls", &slow, "number"),
        column(recording, "syscalls", &slow, "ioctl"),
        column(recording, "syscalls", &slow, "took"),
    );
    for i in 0..slow.len() {
        let label = call_label(numbers[i], ioctls[i]);
        if !keep(slow.stream[i], &fields(&label, Some(tooks[i])))? {
            continue;
        }
        let row = called.entry(label).or_default();
        row.slow.push(tooks[i]);
        if !whole {
            row.count += 1;
            row.took += tooks[i];
            *row.threads.entry(slow.stream[i]).or_default() += tooks[i];
        }
    }
    if called.is_empty() {
        return Err("no system calls were recorded: the kernel helper was off, or nothing matched".to_owned());
    }
    let frames = frames_between(recording, from, to);
    let total: u64 = called.values().map(|row| row.took).sum();
    let mut sorted: Vec<(String, Called)> = called.into_iter().collect();
    sorted.sort_by(|a, b| b.1.took.cmp(&a.1.took).then_with(|| a.0.cmp(&b.0)));
    for (_, row) in &mut sorted {
        row.slow.sort_unstable();
    }
    let name = |stream: u32| recording.named(stream);
    if ask.json {
        let value = json!({
            "by": "syscall",
            "frames": frames,
            "ms_a_frame": total as f64 / frames as f64 / 1e6,
            "rows": sorted.iter().take(ask.limit).map(|(label, row)| json!({
                "syscall": label,
                "ms_a_frame": row.took as f64 / frames as f64 / 1e6,
                "calls_a_frame": row.count as f64 / frames as f64,
                "mean_us": row.took as f64 / row.count.max(1) as f64 / 1e3,
                "slow": row.slow.len(),
                "slow_p99_ms": (!row.slow.is_empty()).then(|| percentile(&row.slow, 99) as f64 / 1e6),
                "slow_max_ms": row.slow.last().map(|&took| took as f64 / 1e6),
                "threads": top(&row.threads, row.took, &name, 3),
            })).collect::<Vec<_>>(),
        });
        return Ok(format!("{value}\n"));
    }
    let mut out = String::new();
    let _ = writeln!(out, "time inside system calls, blocked included, all threads summed: {} ms a frame over {frames} frames", ms(total / frames));
    let _ = writeln!(out, "{:>9} {:>7} {:>10} {:>8} {:>7} {:>9}  syscall · threads", "ms/frame", "share", "calls/fr", "mean µs", "slow", "p99 ms");
    for (label, row) in sorted.iter().take(ask.limit) {
        let p99 = if row.slow.is_empty() { String::new() } else { ms(percentile(&row.slow, 99)) };
        let _ = writeln!(
            out,
            "{:>9} {:>7} {:>10.1} {:>8.1} {:>7} {:>9}  {label} · {}",
            ms(row.took / frames),
            percent(row.took, total),
            row.count as f64 / frames as f64,
            row.took as f64 / row.count.max(1) as f64 / 1e3,
            row.slow.len(),
            p99,
            top(&row.threads, row.took, &name, 2)
        );
    }
    if sorted.len() > ask.limit {
        let _ = writeln!(out, "{} more: -n shows them", sorted.len() - ask.limit);
    }
    let _ = writeln!(out, "slow: calls of 50 µs or more, the only ones timed one by one · fields for --where: syscall, thread, ms (the slow ones only)");
    Ok(out)
}

#[derive(Default)]
struct Waited {
    took: u64,
    held: u64,
    count: u64,
    each: Vec<u64>,
    wakers: HashMap<String, u64>,
}

const CALL_SLACK: u64 = 50_000;

pub fn waits(recording: &Recording, ask: &Ask<'_>) -> Result<String, String> {
    let (from, to) = recording.window(ask.frames)?;
    let keep = filter(recording, ask)?;
    /// A wait: its stream, start, end and what it was on.
    type WaitSpan = (u32, u64, u64, (Option<pengvin_probe::Wait>, u32, u64));
    let (held, wakes_rows, slow, switched, found) = std::thread::scope(|scope| {
        let held = scope.spawn(|| super::holds::holds(recording, from, to).ok());
        let wakes = scope.spawn(|| recording.rows_between("wakes", from.saturating_sub(1_000_000_000), to));
        let slow = scope.spawn(|| recording.rows_between("syscalls", from.saturating_sub(1_000_000_000), to));
        let switched = scope.spawn(|| recording.switched(from.saturating_sub(1_000_000_000), to));
        let found: Vec<Vec<WaitSpan>> = recording.scan(from, to, None, |all: &mut Vec<WaitSpan>, stream, events| {
            for event in events {
                if let What::Wait { place, took, kind, object, .. } = event.what
                    && event.at >= from
                    && event.at <= to
                {
                    all.push((stream, event.at, event.at + took, (kind, place, object)));
                }
            }
        });
        (held.join().ok().flatten(), wakes.join().unwrap_or_default(), slow.join().unwrap_or_default(), switched.join().unwrap_or_default(), found)
    });
    let wakers = column(recording, "wakes", &wakes_rows, "waker");
    let mut wakes: HashMap<u32, Vec<(u64, u32)>> = HashMap::new();
    for i in 0..wakes_rows.len() {
        wakes.entry(wakes_rows.stream[i]).or_default().push((wakes_rows.t[i], wakers[i] as u32));
    }
    for list in wakes.values_mut() {
        list.sort_unstable();
    }
    let (numbers, ioctls, tooks) = (column(recording, "syscalls", &slow, "number"), column(recording, "syscalls", &slow, "ioctl"), column(recording, "syscalls", &slow, "took"));
    let mut calls: HashMap<u32, Vec<(u64, u64, String)>> = HashMap::new();
    for i in 0..slow.len() {
        calls.entry(slow.stream[i]).or_default().push((slow.t[i], slow.t[i] + tooks[i], call_label(numbers[i], ioctls[i])));
    }
    for list in calls.values_mut() {
        list.sort_by_key(|call| call.0);
    }
    let on_path = |stream: u32, began: u64, ended: u64| held.as_ref().and_then(|held| held.on_path.get(stream as usize)).map_or(0, |spans| super::path::overlap(spans, began, ended));
    let mut rows: HashMap<String, Waited> = HashMap::new();
    let mut covered: HashMap<u32, Vec<(u64, u64)>> = HashMap::new();
    let waker = |stream: u32, began: u64, ended: u64| {
        let list = wakes.get(&stream)?;
        let switches = switched.get(stream as usize).map_or(&[][..], Vec::as_slice);
        super::path::wake_for(list, switches, began, ended).map(|(tid, _)| tid)
    };
    let mut add = |stream: u32, label: String, began: u64, ended: u64, waker: Option<u32>| -> Result<(), String> {
        let took = ended.saturating_sub(began);
        let who = waker.map_or_else(|| "nobody seen".to_owned(), |tid| recording.waker(tid));
        let get = |field: &str| -> Option<String> {
            Some(match field {
                "wait" => label.clone(),
                "woken_by" => who.clone(),
                "ms" => format!("{}", took as f64 / 1e6),
                _ => return None,
            })
        };
        if !keep(stream, &get)? {
            return Ok(());
        }
        let row = rows.entry(label).or_default();
        row.took += took;
        row.held += on_path(stream, began, ended);
        row.count += 1;
        row.each.push(took);
        *row.wakers.entry(who).or_default() += took;
        Ok(())
    };
    let mut labels: HashMap<(Option<pengvin_probe::Wait>, u32, u64), String> = HashMap::new();
    for (stream, began, ended, what) in found.into_iter().flatten() {
        let label = labels.entry(what).or_insert_with(|| recording.waited(what.0, what.1, what.2)).clone();
        add(stream, label, began, ended, waker(stream, began, ended))?;
        covered.entry(stream).or_default().push((began, ended));
    }
    for list in covered.values_mut() {
        list.sort_unstable();
    }
    for (stream, list) in switched.iter().enumerate() {
        let stream = stream as u32;
        let mut left: Option<(u64, bool)> = None;
        for &(t, how) in list {
            if how != SWITCH_IN {
                left = Some((t, how == SWITCH_PREEMPTED));
                continue;
            }
            let Some((out, preempted)) = left.take() else {
                continue;
            };
            if out < from || t > to {
                continue;
            }
            let inside = covered.get(&stream).is_some_and(|list| {
                let at = list.partition_point(|&(began, _)| began <= out);
                at > 0 && list[at - 1].1 >= t
            });
            if inside {
                continue;
            }
            let label = if preempted {
                "off cpu: preempted, ready to run".to_owned()
            } else {
                match calls.get(&stream).and_then(|list| {
                    let at = list.partition_point(|call| call.0 <= out);
                    list[..at].last().filter(|call| call.1 + CALL_SLACK >= t)
                }) {
                    Some((.., name)) => format!("off cpu: blocked in {name}"),
                    None => "off cpu: blocked in the kernel".to_owned(),
                }
            };
            let who = if preempted { None } else { waker(stream, out, t) };
            add(stream, label, out, t, who)?;
        }
    }
    if rows.is_empty() {
        return Err("no waits were recorded here".to_owned());
    }
    let frames = frames_between(recording, from, to);
    let total: u64 = rows.values().map(|row| row.took).sum();
    let on_frame: u64 = rows.values().map(|row| row.held).sum();
    let mut sorted: Vec<(String, Waited)> = rows.into_iter().collect();
    sorted.sort_by(|a, b| b.1.held.cmp(&a.1.held).then_with(|| b.1.took.cmp(&a.1.took)).then_with(|| a.0.cmp(&b.0)));
    for (_, row) in &mut sorted {
        row.each.sort_unstable();
    }
    let woke = |row: &Waited, most: usize| {
        let mut list: Vec<(&String, &u64)> = row.wakers.iter().collect();
        list.sort_by_key(|&(who, took)| (std::cmp::Reverse(*took), who.clone()));
        let mut parts: Vec<String> = list.iter().take(most).map(|(who, took)| format!("{who} {}", percent(**took, row.took))).collect();
        if list.len() > most {
            parts.push(format!("{} more", list.len() - most));
        }
        parts.join(", ")
    };
    if ask.json {
        let value = json!({
            "by": "wait",
            "frames": frames,
            "rows": sorted.iter().take(ask.limit).map(|(label, row)| json!({
                "wait": label,
                "ms_a_frame": row.took as f64 / frames as f64 / 1e6,
                "on_the_frames_path_ms_a_frame": row.held as f64 / frames as f64 / 1e6,
                "times_a_frame": row.count as f64 / frames as f64,
                "p50_ms": percentile(&row.each, 50) as f64 / 1e6,
                "p99_ms": percentile(&row.each, 99) as f64 / 1e6,
                "woken_by": woke(row, 4),
            })).collect::<Vec<Value>>(),
        });
        return Ok(format!("{value}\n"));
    }
    let mut out = String::new();
    let _ = writeln!(out, "waits and time off cpu over {frames} frames, every thread summed: {} ms a frame, {} of it while a frame waited through the thread", ms(total / frames), ms(on_frame / frames));
    let _ = writeln!(out, "{:>9} {:>9} {:>9} {:>14}  wait · woken by", "on path", "ms/frame", "times/fr", "p50/p99 ms");
    let shown: Vec<&(String, Waited)> = sorted.iter().filter(|(_, row)| row.held > 0 || held.is_none()).collect();
    for (label, row) in shown.iter().take(ask.limit) {
        let _ = writeln!(
            out,
            "{:>9} {:>9} {:>9.1} {:>14}  {label} · {}",
            ms(row.held / frames),
            ms(row.took / frames),
            row.count as f64 / frames as f64,
            format!("{}/{}", ms(percentile(&row.each, 50)), ms(percentile(&row.each, 99))),
            woke(row, 2)
        );
    }
    if shown.len() > ask.limit {
        let _ = writeln!(out, "{} more: -n shows them", shown.len() - ask.limit);
    }
    let parked: Vec<&(String, Waited)> = sorted.iter().filter(|(_, row)| row.held == 0 && held.is_some()).collect();
    if !parked.is_empty() {
        let took: u64 = parked.iter().map(|(_, row)| row.took).sum();
        let most: Vec<String> = parked.iter().take(3).map(|(label, row)| format!("{label} {}", ms(row.took / frames))).collect();
        let _ = writeln!(out, "{:>9} {:>9}  {} waits never on a frame's path, threads with nothing to do: {}", "", ms(took / frames), parked.len(), most.join(" · "));
    }
    let _ = writeln!(out, "on path: the part of the wait a frame was waiting through, followed back from the title's main thread, its list recorders, the frame's thread and the card");
    let _ = writeln!(out, "fields for --where: wait, woken_by, thread, ms");
    Ok(out)
}
