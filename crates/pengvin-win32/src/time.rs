
#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]

use std::ptr;

pub type BOOL = i32;
pub type NTSTATUS = i32;

pub const FALSE: BOOL = 0;
pub const TRUE: BOOL = 1;
pub const INFINITE: u32 = 0xFFFF_FFFF;

pub const STATUS_SUCCESS: NTSTATUS = 0;
pub const STATUS_INVALID_PARAMETER: NTSTATUS = 0xC000_000Du32 as i32;
pub const STATUS_USER_APC: NTSTATUS = 0x0000_00C0;

const ERROR_INVALID_PARAMETER: u32 = 87;

/// QPC frequency in Hz: 10 MHz (100 ns ticks), matching Windows 10/11 and the
/// console hardware timer.
pub const QPC_FREQUENCY: i64 = 10_000_000;

const TICKS_PER_SEC: u64 = 10_000_000;
const NS_PER_SEC: i64 = 1_000_000_000;
const WINDOWS_TO_UNIX_EPOCH_SECS: i64 = 11_644_473_600;
const WINDOWS_TO_UNIX_EPOCH_DAYS: i64 = 134_774;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FILETIME {
    pub dwLowDateTime: u32,
    pub dwHighDateTime: u32,
}

impl FILETIME {
    #[inline]
    pub fn from_ticks(ticks: u64) -> Self {
        Self {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        }
    }

    #[inline]
    pub fn to_ticks(self) -> u64 {
        u64::from(self.dwLowDateTime) | (u64::from(self.dwHighDateTime) << 32)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SYSTEMTIME {
    pub wYear: u16,
    pub wMonth: u16,
    pub wDayOfWeek: u16,
    pub wDay: u16,
    pub wHour: u16,
    pub wMinute: u16,
    pub wSecond: u16,
    pub wMilliseconds: u16,
}

#[inline]
pub(crate) fn clock_now(clock_id: libc::clockid_t) -> libc::timespec {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `timespec` for a known Linux clock id.
    let rc = unsafe { libc::clock_gettime(clock_id, &mut ts) };
    debug_assert_eq!(rc, 0, "clock_gettime failed");
    ts
}

#[inline]
pub(crate) fn timespec_add_ns(base: libc::timespec, ns: u64) -> libc::timespec {
    let add_sec = (ns / (NS_PER_SEC as u64)) as i64;
    let add_nsec = (ns % (NS_PER_SEC as u64)) as i64;
    let mut nsec = base.tv_nsec + add_nsec;
    let mut sec = base.tv_sec.saturating_add(add_sec);
    if nsec >= NS_PER_SEC {
        nsec -= NS_PER_SEC;
        sec = sec.saturating_add(1);
    }
    libc::timespec {
        tv_sec: sec,
        tv_nsec: nsec,
    }
}

#[inline]
pub(crate) fn monotonic_deadline_ms(ms: u32) -> Option<libc::timespec> {
    if ms == INFINITE {
        return None;
    }
    let now = clock_now(libc::CLOCK_MONOTONIC);
    Some(timespec_add_ns(now, u64::from(ms) * 1_000_000))
}

fn sleep_until(clock_id: libc::clockid_t, target: &libc::timespec) {
    let _waiting = pengvin_probe::waiting(pengvin_probe::Wait::Sleep, 0, 0);
    loop {
        // SAFETY: `target` is a valid absolute `timespec`; `rem` is null as
        // permitted with `TIMER_ABSTIME`.
        let rc = unsafe {
            libc::clock_nanosleep(clock_id, libc::TIMER_ABSTIME, target, ptr::null_mut())
        };
        if rc == 0 || rc != libc::EINTR {
            break;
        }
    }
}

/// # Safety
///
/// `lpFrequency` must be null or point to a writable `i64`.
pub unsafe extern "win64" fn QueryPerformanceFrequency(lpFrequency: *mut i64) -> BOOL {
    if lpFrequency.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: caller guarantees `lpFrequency` is valid and writable.
    unsafe { lpFrequency.write_unaligned(QPC_FREQUENCY) };
    TRUE
}

/// # Safety
///
/// `lpPerformanceCount` must be null or point to a writable `i64`.
pub unsafe extern "win64" fn QueryPerformanceCounter(lpPerformanceCount: *mut i64) -> BOOL {
    if lpPerformanceCount.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let ticks = qpc_ticks(clock_now(libc::CLOCK_MONOTONIC_RAW));
    // SAFETY: caller guarantees `lpPerformanceCount` is valid and writable.
    unsafe { lpPerformanceCount.write_unaligned(ticks) };
    TRUE
}

pub(crate) fn qpc_ticks(ts: libc::timespec) -> i64 {
    ts.tv_sec
        .saturating_mul(QPC_FREQUENCY)
        .saturating_add(ts.tv_nsec / 100)
}

pub extern "win64" fn GetTickCount64() -> u64 {
    let ts = clock_now(libc::CLOCK_MONOTONIC_RAW);
    (ts.tv_sec as u64)
        .saturating_mul(1_000)
        .saturating_add((ts.tv_nsec as u64) / 1_000_000)
}

pub extern "win64" fn GetTickCount() -> u32 {
    GetTickCount64() as u32
}

pub extern "win64" fn SwitchToThread() -> BOOL {
    // `sched_yield` cannot fail on Linux, so the answer is always that it yielded.
    std::thread::yield_now();
    TRUE
}

pub extern "win64" fn Sleep(dwMilliseconds: u32) {
    let _ = SleepEx(dwMilliseconds, FALSE);
}

thread_local! {
    static PUMP_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The wait that replaces the audio pump's sleep, registered by the audio backend. It returns
/// `false` when it did not wait (no active consumer), and the sleep then runs normally.
static PUMP_WAIT: std::sync::OnceLock<fn(u32) -> bool> = std::sync::OnceLock::new();

pub fn set_pump_wait(wait: fn(u32) -> bool) {
    let _ = PUMP_WAIT.set(wait);
}

pub fn mark_pump_thread() {
    PUMP_THREAD.with(|c| c.set(true));
}

pub extern "win64" fn SleepEx(dwMilliseconds: u32, bAlertable: BOOL) -> u32 {
    // Only the pump's plain finite sleeps go to the pump wait. Alertable sleeps still deliver APCs,
    // and `Sleep(0)` still yields.
    if dwMilliseconds != INFINITE
        && dwMilliseconds != 0
        && bAlertable == 0
        && PUMP_THREAD.with(|c| c.get())
        && let Some(wait) = PUMP_WAIT.get()
            && wait(dwMilliseconds) {
                return 0;
            }
    if bAlertable != 0 {
        let ran = if dwMilliseconds == 0 {
            crate::apc::deliver_current() || {
                std::thread::yield_now();
                false
            }
        } else {
            crate::apc::alertable_sleep(crate::apc::SleepUntil::Monotonic(monotonic_deadline_ms(
                dwMilliseconds,
            )))
        };
        return if ran {
            crate::sync::WAIT_IO_COMPLETION
        } else {
            0
        };
    }
    if dwMilliseconds == 0 {
        std::thread::yield_now();
        return 0;
    }
    if dwMilliseconds == INFINITE {
        loop {
            let target =
                timespec_add_ns(clock_now(libc::CLOCK_MONOTONIC), 3_600 * NS_PER_SEC as u64);
            sleep_until(libc::CLOCK_MONOTONIC, &target);
        }
    }
    let target = timespec_add_ns(
        clock_now(libc::CLOCK_MONOTONIC),
        u64::from(dwMilliseconds) * 1_000_000,
    );
    sleep_until(libc::CLOCK_MONOTONIC, &target);
    0
}

/// # Safety
///
/// `delay_interval` must be null or point to a readable `i64`.
pub unsafe extern "win64" fn NtDelayExecution(
    alertable: u8,
    delay_interval: *const i64,
) -> NTSTATUS {
    if delay_interval.is_null() {
        return STATUS_INVALID_PARAMETER;
    }
    // SAFETY: caller guarantees `delay_interval` is readable.
    let interval = unsafe { delay_interval.read_unaligned() };
    if alertable != 0 {
        return if delay_alertable(interval) {
            STATUS_USER_APC
        } else {
            STATUS_SUCCESS
        };
    }
    if interval == 0 {
        std::thread::yield_now();
        return STATUS_SUCCESS;
    }
    if interval < 0 {
        let ticks_100ns = interval.unsigned_abs();
        let ns = ticks_100ns.saturating_mul(100);
        let target = timespec_add_ns(clock_now(libc::CLOCK_MONOTONIC), ns);
        sleep_until(libc::CLOCK_MONOTONIC, &target);
        return STATUS_SUCCESS;
    }
    if let Some(target) = realtime_deadline(interval) {
        sleep_until(libc::CLOCK_REALTIME, &target);
    }
    STATUS_SUCCESS
}

/// An absolute NT time as a `CLOCK_REALTIME` deadline; `None` before the Unix epoch.
fn realtime_deadline(interval: i64) -> Option<libc::timespec> {
    let unix_ticks =
        (interval as u64).checked_sub((WINDOWS_TO_UNIX_EPOCH_SECS as u64) * TICKS_PER_SEC)?;
    Some(libc::timespec {
        tv_sec: (unix_ticks / TICKS_PER_SEC) as i64,
        tv_nsec: ((unix_ticks % TICKS_PER_SEC) * 100) as i64,
    })
}

fn delay_alertable(interval: i64) -> bool {
    use crate::apc::{SleepUntil, alertable_sleep, deliver_current};
    if interval == 0 {
        return deliver_current() || {
            std::thread::yield_now();
            false
        };
    }
    if interval < 0 {
        let ns = interval.unsigned_abs().saturating_mul(100);
        let target = timespec_add_ns(clock_now(libc::CLOCK_MONOTONIC), ns);
        return alertable_sleep(SleepUntil::Monotonic(Some(target)));
    }
    match realtime_deadline(interval) {
        Some(target) => alertable_sleep(SleepUntil::Realtime(target)),
        None => deliver_current(),
    }
}

fn realtime_filetime_ticks() -> u64 {
    let ts = clock_now(libc::CLOCK_REALTIME);
    let secs = ts.tv_sec + WINDOWS_TO_UNIX_EPOCH_SECS;
    if secs < 0 {
        return 0;
    }
    (secs as u64)
        .saturating_mul(TICKS_PER_SEC)
        .saturating_add((ts.tv_nsec as u64) / 100)
}

/// # Safety
///
/// `lpSystemTimeAsFileTime` must be null or point to a writable [`FILETIME`].
pub unsafe extern "win64" fn GetSystemTimeAsFileTime(lpSystemTimeAsFileTime: *mut FILETIME) {
    if lpSystemTimeAsFileTime.is_null() {
        return;
    }
    let ft = FILETIME::from_ticks(realtime_filetime_ticks());
    // SAFETY: caller guarantees pointer is writable.
    unsafe { lpSystemTimeAsFileTime.write_unaligned(ft) };
}

/// # Safety
///
/// `lpSystemTimeAsFileTime` must be null or point to a writable [`FILETIME`].
pub unsafe extern "win64" fn GetSystemTimePreciseAsFileTime(lpSystemTimeAsFileTime: *mut FILETIME) {
    // SAFETY: same contract as `GetSystemTimeAsFileTime`; Linux `CLOCK_REALTIME`
    // is already sub-microsecond via vDSO.
    unsafe { GetSystemTimeAsFileTime(lpSystemTimeAsFileTime) };
}

fn civil_from_unix_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

fn unix_days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(m);
    let d = u64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn is_leap_year(year: u16) -> bool {
    let y = u32::from(year);
    (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400)
}

fn days_in_month(year: u16, month: u16) -> u16 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// # Safety
///
/// `lpFileTime` must be readable and `lpSystemTime` must be writable (or null,
/// in which case `FALSE` is returned).
pub unsafe extern "win64" fn FileTimeToSystemTime(
    lpFileTime: *const FILETIME,
    lpSystemTime: *mut SYSTEMTIME,
) -> BOOL {
    if lpFileTime.is_null() || lpSystemTime.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: caller guarantees `lpFileTime` is readable.
    let ticks = unsafe { lpFileTime.read_unaligned() }.to_ticks();
    // Windows rejects values with the sign bit set (year > 30827).
    if (ticks as i64) < 0 {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let total_secs = ticks / TICKS_PER_SEC;
    let sub_ticks = ticks % TICKS_PER_SEC;
    let ms = (sub_ticks / 10_000) as u16;
    let sec = (total_secs % 60) as u16;
    let total_mins = total_secs / 60;
    let min = (total_mins % 60) as u16;
    let total_hours = total_mins / 60;
    let hour = (total_hours % 24) as u16;
    let win_days = (total_hours / 24) as i64;
    let unix_days = win_days - WINDOWS_TO_UNIX_EPOCH_DAYS;
    let (year, month, day) = civil_from_unix_days(unix_days);
    if !(1601..=30827).contains(&year) {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // 1601-01-01 was a Monday (1).
    let dow = ((win_days + 1).rem_euclid(7)) as u16;
    let st = SYSTEMTIME {
        wYear: year as u16,
        wMonth: month as u16,
        wDayOfWeek: dow,
        wDay: day as u16,
        wHour: hour,
        wMinute: min,
        wSecond: sec,
        wMilliseconds: ms,
    };
    // SAFETY: caller guarantees `lpSystemTime` is writable.
    unsafe { lpSystemTime.write_unaligned(st) };
    TRUE
}

/// # Safety
///
/// `lpSystemTime` must be readable and `lpFileTime` must be writable (or null,
/// in which case `FALSE` is returned).
pub unsafe extern "win64" fn SystemTimeToFileTime(
    lpSystemTime: *const SYSTEMTIME,
    lpFileTime: *mut FILETIME,
) -> BOOL {
    if lpSystemTime.is_null() || lpFileTime.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: caller guarantees `lpSystemTime` is readable.
    let st = unsafe { lpSystemTime.read_unaligned() };
    let max_day = days_in_month(st.wYear, st.wMonth);
    if st.wYear < 1601
        || st.wYear > 30827
        || max_day == 0
        || st.wDay < 1
        || st.wDay > max_day
        || st.wHour >= 24
        || st.wMinute >= 60
        || st.wSecond >= 60
        || st.wMilliseconds >= 1000
    {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let unix_days = unix_days_from_civil(
        i64::from(st.wYear),
        u32::from(st.wMonth),
        u32::from(st.wDay),
    );
    let win_days = (unix_days + WINDOWS_TO_UNIX_EPOCH_DAYS) as u64;
    let secs = win_days * 86_400
        + u64::from(st.wHour) * 3_600
        + u64::from(st.wMinute) * 60
        + u64::from(st.wSecond);
    let ticks = secs * TICKS_PER_SEC + u64::from(st.wMilliseconds) * 10_000;
    // SAFETY: caller guarantees `lpFileTime` is writable.
    unsafe { lpFileTime.write_unaligned(FILETIME::from_ticks(ticks)) };
    TRUE
}

/// # Safety
///
/// `lpSystemTime` must be null or point to a writable [`SYSTEMTIME`].
pub unsafe extern "win64" fn GetSystemTime(lpSystemTime: *mut SYSTEMTIME) {
    if lpSystemTime.is_null() {
        return;
    }
    let ft = FILETIME::from_ticks(realtime_filetime_ticks());
    // SAFETY: `ft` is on our stack; `lpSystemTime` is caller's writable pointer.
    unsafe {
        let _ = FileTimeToSystemTime(&ft, lpSystemTime);
    }
}

/// # Safety
///
/// `lpSystemTime` must be null or point to a writable [`SYSTEMTIME`].
pub unsafe extern "win64" fn GetLocalTime(lpSystemTime: *mut SYSTEMTIME) {
    if lpSystemTime.is_null() {
        return;
    }
    let ts = clock_now(libc::CLOCK_REALTIME);
    // SAFETY: `tm` is POD and initialized by `localtime_r`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointers to stack `time_t` and `tm`.
    let res = unsafe { libc::localtime_r(&ts.tv_sec, &mut tm) };
    if res.is_null() {
        // Fallback to UTC if localtime_r ever fails.
        // SAFETY: `lpSystemTime` is caller's writable pointer.
        unsafe { GetSystemTime(lpSystemTime) };
        return;
    }
    let st = SYSTEMTIME {
        wYear: (tm.tm_year + 1900) as u16,
        wMonth: (tm.tm_mon + 1) as u16,
        wDayOfWeek: tm.tm_wday as u16,
        wDay: tm.tm_mday as u16,
        wHour: tm.tm_hour as u16,
        wMinute: tm.tm_min as u16,
        wSecond: tm.tm_sec.min(59) as u16,
        wMilliseconds: (ts.tv_nsec / 1_000_000) as u16,
    };
    // SAFETY: caller guarantees `lpSystemTime` is writable.
    unsafe { lpSystemTime.write_unaligned(st) };
}

/// Seconds local time is ahead of UTC now (`tm_gmtoff` of `localtime_r` of
/// the current time): the offset [`GetLocalTime`] applies, so the conversions
/// below agree with it. `0` if `localtime_r` fails, as [`GetLocalTime`] falls
/// back to UTC.
pub(crate) fn local_offset_secs() -> i64 {
    let ts = clock_now(libc::CLOCK_REALTIME);
    // SAFETY: `tm` is POD and initialized by `localtime_r`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointers to stack `time_t` and `tm`.
    if unsafe { libc::localtime_r(&ts.tv_sec, &mut tm) }.is_null() {
        return 0;
    }
    tm.tm_gmtoff
}

/// `ticks` moved by `secs` seconds, wrapping as Wine's `LARGE_INTEGER` sums.
fn shift_ticks(ticks: u64, secs: i64) -> u64 {
    ticks.wrapping_add_signed(secs.wrapping_mul(TICKS_PER_SEC as i64))
}

/// `FileTimeToLocalFileTime`: UTC to local by the bias in effect now, not
/// the one at the given time (Windows and Wine's `RtlSystemTimeToLocalTime`
/// alike), the same as [`GetLocalTime`]'s.
/// # Safety
///
/// `lpFileTime` must be readable and `lpLocalFileTime` writable (they may be
/// the same).
pub unsafe extern "win64" fn FileTimeToLocalFileTime(
    lpFileTime: *const FILETIME,
    lpLocalFileTime: *mut FILETIME,
) -> BOOL {
    if lpFileTime.is_null() || lpLocalFileTime.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: caller's promise.
    let utc = unsafe { lpFileTime.read_unaligned() }.to_ticks();
    let local = FILETIME::from_ticks(shift_ticks(utc, local_offset_secs()));
    // SAFETY: caller's promise.
    unsafe { lpLocalFileTime.write_unaligned(local) };
    TRUE
}

/// # Safety
///
/// `lpLocalFileTime` must be readable and `lpFileTime` writable (they may be
/// the same).
pub unsafe extern "win64" fn LocalFileTimeToFileTime(
    lpLocalFileTime: *const FILETIME,
    lpFileTime: *mut FILETIME,
) -> BOOL {
    if lpLocalFileTime.is_null() || lpFileTime.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: caller's promise.
    let local = unsafe { lpLocalFileTime.read_unaligned() }.to_ticks();
    let utc = FILETIME::from_ticks(shift_ticks(local, local_offset_secs().wrapping_neg()));
    // SAFETY: caller's promise.
    unsafe { lpFileTime.write_unaligned(utc) };
    TRUE
}

/// # Safety
///
/// Non-null output pointers must be writable.
pub unsafe extern "win64" fn GetSystemTimeAdjustment(
    lpTimeAdjustment: *mut u32,
    lpTimeIncrement: *mut u32,
    lpTimeAdjustmentDisabled: *mut BOOL,
) -> BOOL {
    if lpTimeAdjustment.is_null() || lpTimeIncrement.is_null() || lpTimeAdjustmentDisabled.is_null()
    {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    const DEFAULT_INCREMENT_100NS: u32 = 156_250;
    // SAFETY: all three pointers checked non-null and promised writable.
    unsafe {
        lpTimeAdjustment.write_unaligned(DEFAULT_INCREMENT_100NS);
        lpTimeIncrement.write_unaligned(DEFAULT_INCREMENT_100NS);
        lpTimeAdjustmentDisabled.write_unaligned(TRUE);
    }
    TRUE
}

unsafe fn write_utf16_output(s: &str, out: *mut u16, cap: i32) -> i32 {
    let units: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    let needed = units.len() as i32;
    if cap == 0 {
        return needed;
    }
    if out.is_null() || cap < needed {
        crate::thread::set_last_error(122); // ERROR_INSUFFICIENT_BUFFER
        return 0;
    }
    for (i, u) in units.into_iter().enumerate() {
        // SAFETY: `i < needed <= cap`, caller guarantees `out` holds `cap` `u16`s.
        unsafe { out.add(i).write_unaligned(u) };
    }
    needed
}

/// # Safety
///
/// Non-null input pointers must be readable; `lpDateStr` must hold `cchDate`
/// writable `u16`s when `cchDate > 0`.
pub unsafe extern "win64" fn GetDateFormatEx(
    _lpLocaleName: *const u16,
    _dwFlags: u32,
    lpDate: *const SYSTEMTIME,
    _lpFormat: *const u16,
    lpDateStr: *mut u16,
    cchDate: i32,
    _lpCalendar: *const u16,
) -> i32 {
    if cchDate < 0 {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let st = if lpDate.is_null() {
        let mut now = SYSTEMTIME::default();
        // SAFETY: `now` is on our stack.
        unsafe { GetLocalTime(&mut now) };
        now
    } else {
        // SAFETY: caller guarantees `lpDate` is readable.
        unsafe { lpDate.read_unaligned() }
    };
    let formatted = format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay);
    // SAFETY: caller guarantees `lpDateStr` holds `cchDate` units if `cchDate > 0`.
    unsafe { write_utf16_output(&formatted, lpDateStr, cchDate) }
}

/// # Safety
///
/// Non-null input pointers must be readable; `lpTimeStr` must hold `cchTime`
/// writable `u16`s when `cchTime > 0`.
pub unsafe extern "win64" fn GetTimeFormatEx(
    _lpLocaleName: *const u16,
    _dwFlags: u32,
    lpTime: *const SYSTEMTIME,
    _lpFormat: *const u16,
    lpTimeStr: *mut u16,
    cchTime: i32,
) -> i32 {
    if cchTime < 0 {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let st = if lpTime.is_null() {
        let mut now = SYSTEMTIME::default();
        // SAFETY: `now` is on our stack.
        unsafe { GetLocalTime(&mut now) };
        now
    } else {
        // SAFETY: caller guarantees `lpTime` is readable.
        unsafe { lpTime.read_unaligned() }
    };
    let formatted = format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond);
    // SAFETY: caller guarantees `lpTimeStr` holds `cchTime` units if `cchTime > 0`.
    unsafe { write_utf16_output(&formatted, lpTimeStr, cchTime) }
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "QueryPerformanceFrequency" => QueryPerformanceFrequency as *const () as usize,
        "QueryPerformanceCounter" => QueryPerformanceCounter as *const () as usize,
        "GetTickCount64" => GetTickCount64 as *const () as usize,
        "GetTickCount" => GetTickCount as *const () as usize,
        "SwitchToThread" => SwitchToThread as *const () as usize,
        "Sleep" => Sleep as *const () as usize,
        "SleepEx" => SleepEx as *const () as usize,
        "NtDelayExecution" => NtDelayExecution as *const () as usize,
        "GetSystemTimeAsFileTime" => GetSystemTimeAsFileTime as *const () as usize,
        "GetSystemTimePreciseAsFileTime" => GetSystemTimePreciseAsFileTime as *const () as usize,
        "FileTimeToSystemTime" => FileTimeToSystemTime as *const () as usize,
        "SystemTimeToFileTime" => SystemTimeToFileTime as *const () as usize,
        "FileTimeToLocalFileTime" => FileTimeToLocalFileTime as *const () as usize,
        "LocalFileTimeToFileTime" => LocalFileTimeToFileTime as *const () as usize,
        "GetSystemTime" => GetSystemTime as *const () as usize,
        "GetLocalTime" => GetLocalTime as *const () as usize,
        "GetSystemTimeAdjustment" => GetSystemTimeAdjustment as *const () as usize,
        "GetDateFormatEx" => GetDateFormatEx as *const () as usize,
        "GetTimeFormatEx" => GetTimeFormatEx as *const () as usize,
        _ => return None,
    };
    Some(addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn qpc_is_monotonic_and_10mhz() {
        let mut freq = 0i64;
        assert_eq!(unsafe { QueryPerformanceFrequency(&mut freq) }, TRUE);
        assert_eq!(freq, 10_000_000);
        assert_eq!(unsafe { QueryPerformanceFrequency(ptr::null_mut()) }, FALSE);
        assert_eq!(unsafe { QueryPerformanceCounter(ptr::null_mut()) }, FALSE);

        let mut prev = 0i64;
        assert_eq!(unsafe { QueryPerformanceCounter(&mut prev) }, TRUE);
        assert!(prev > 0);
        for _ in 0..10_000 {
            let mut cur = 0i64;
            assert_eq!(unsafe { QueryPerformanceCounter(&mut cur) }, TRUE);
            assert!(cur >= prev, "QPC stepped backwards: {prev} -> {cur}");
            prev = cur;
        }
    }

    #[test]
    fn nt_delay_execution_relative_zero_and_absolute() {
        assert_eq!(
            unsafe { NtDelayExecution(0, ptr::null()) },
            STATUS_INVALID_PARAMETER
        );

        let zero = 0i64;
        assert_eq!(unsafe { NtDelayExecution(0, &zero) }, STATUS_SUCCESS);

        let rel = -120_000i64;
        let t0 = Instant::now();
        assert_eq!(unsafe { NtDelayExecution(0, &rel) }, STATUS_SUCCESS);
        let elapsed_ms = t0.elapsed().as_millis();
        assert!(
            elapsed_ms >= 10,
            "NtDelayExecution woke too early: {elapsed_ms} ms"
        );

        let past = 1i64;
        assert_eq!(unsafe { NtDelayExecution(0, &past) }, STATUS_SUCCESS);
        assert!(realtime_deadline(past).is_none());
        let deadline = realtime_deadline(116_444_736_000_000_000 + 15_000_001).unwrap();
        assert_eq!((deadline.tv_sec, deadline.tv_nsec), (1, 500_000_100));

        let t2 = Instant::now();
        let mut now_ft = FILETIME::default();
        unsafe { GetSystemTimePreciseAsFileTime(&mut now_ft) };
        let future = (now_ft.to_ticks() + 120_000) as i64;
        assert_eq!(unsafe { NtDelayExecution(0, &future) }, STATUS_SUCCESS);
        assert!(t2.elapsed().as_millis() >= 8);
    }

    #[test]
    fn filetime_systemtime_and_format_round_trip() {
        let epoch_ft = FILETIME::from_ticks(0);
        let mut st = SYSTEMTIME::default();
        assert_eq!(unsafe { FileTimeToSystemTime(&epoch_ft, &mut st) }, TRUE);
        assert_eq!(
            st,
            SYSTEMTIME {
                wYear: 1601,
                wMonth: 1,
                wDayOfWeek: 1,
                wDay: 1,
                wHour: 0,
                wMinute: 0,
                wSecond: 0,
                wMilliseconds: 0,
            }
        );

        let unix_st = SYSTEMTIME {
            wYear: 1970,
            wMonth: 1,
            wDayOfWeek: 4,
            wDay: 1,
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        let mut unix_ft = FILETIME::default();
        assert_eq!(
            unsafe { SystemTimeToFileTime(&unix_st, &mut unix_ft) },
            TRUE
        );
        assert_eq!(unix_ft.to_ticks(), 116_444_736_000_000_000);

        let leap = SYSTEMTIME {
            wYear: 2024,
            wMonth: 2,
            wDayOfWeek: 4,
            wDay: 29,
            wHour: 13,
            wMinute: 45,
            wSecond: 59,
            wMilliseconds: 789,
        };
        let mut leap_ft = FILETIME::default();
        let mut back = SYSTEMTIME::default();
        assert_eq!(unsafe { SystemTimeToFileTime(&leap, &mut leap_ft) }, TRUE);
        assert_eq!(unsafe { FileTimeToSystemTime(&leap_ft, &mut back) }, TRUE);
        assert_eq!(back, leap);

        let bad = SYSTEMTIME {
            wYear: 2023,
            wMonth: 2,
            wDay: 29,
            ..Default::default()
        };
        assert_eq!(unsafe { SystemTimeToFileTime(&bad, &mut leap_ft) }, FALSE);

        let needed = unsafe {
            GetDateFormatEx(
                ptr::null(),
                0,
                &leap,
                ptr::null(),
                ptr::null_mut(),
                0,
                ptr::null(),
            )
        };
        assert_eq!(needed, 11); // "2024-02-29\0"
        let mut buf = [0u16; 16];
        let written = unsafe {
            GetDateFormatEx(
                ptr::null(),
                0,
                &leap,
                ptr::null(),
                buf.as_mut_ptr(),
                buf.len() as i32,
                ptr::null(),
            )
        };
        assert_eq!(written, 11);
        assert_eq!(String::from_utf16_lossy(&buf[..10]), "2024-02-29");

        let t_written = unsafe {
            GetTimeFormatEx(
                ptr::null(),
                0,
                &leap,
                ptr::null(),
                buf.as_mut_ptr(),
                buf.len() as i32,
            )
        };
        assert_eq!(t_written, 9);
        assert_eq!(String::from_utf16_lossy(&buf[..8]), "13:45:59");

        let (mut adj, mut inc, mut dis) = (0u32, 0u32, 0i32);
        assert_eq!(
            unsafe { GetSystemTimeAdjustment(&mut adj, &mut inc, &mut dis) },
            TRUE
        );
        assert_eq!((adj, inc, dis), (156_250, 156_250, TRUE));
    }

}
