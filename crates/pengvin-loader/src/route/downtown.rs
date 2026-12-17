
use crate::script_hook::{Cells, Native, Natives};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use pengvin_probe::Mutex;
use std::time::{Duration, Instant};

pub(crate) const PIN: usize = 0x381_A110;
pub(crate) const UNPIN: usize = 0x205_D410;
const VEHICLE_TASK: u64 = 0xB160_382E_3F59_FF92;
pub(crate) const BLISTA: u64 = 0x2C2A_ED8C_DC20_8C27;
const SPAWN_WAIT: Duration = Duration::from_secs(30);

const ELECT_FRAMES: i64 = 60;
const LOST_FRAMES: i64 = 90;
// While the title streams, its frame counter can run hundreds of frames in a tenth of a second
// between two ticks of a live script thread (#1861): a lost thread is one that is also quiet this long.
const LOST_TIME: Duration = Duration::from_secs(2);
const COLLISION_QUERY_Z: f32 = 100.0;
const SETTLE: Duration = Duration::from_secs(15);
const SETTLE_MIN_TICKS: u32 = 300;
const TELEPORT_WAIT: Duration = Duration::from_secs(60);
const CORNER_WAIT: Duration = Duration::from_secs(120);
const TELEPORT_RETRY_DELAY: Duration = Duration::from_secs(3);
const GROUND_REASSERT: Duration = Duration::from_secs(12);
/// The engine teleport can finish before collision streaming at the corner
/// settles. Count wall time here, not presents, so FPS cannot shorten it.
const POST_TELEPORT_SETTLE: Duration = Duration::from_millis(2500);

fn settle_ready(elapsed: Duration, ticks: u32) -> bool {
    elapsed >= SETTLE && ticks >= SETTLE_MIN_TICKS
}

fn corner_reached(valid: bool, pos: (f32, f32, f32), corner: (f32, f32)) -> bool {
    valid
        && [pos.0, pos.1, pos.2].iter().all(|v| v.is_finite())
        && (pos.0 - corner.0).hypot(pos.1 - corner.1) <= 15.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TeleportOutcome {
    Reached,
    Retry,
    Failed,
}

fn decide_teleport_outcome(reached: bool, total_elapsed: Duration) -> TeleportOutcome {
    if reached {
        TeleportOutcome::Reached
    } else if total_elapsed + TELEPORT_RETRY_DELAY < CORNER_WAIT {
        TeleportOutcome::Retry
    } else {
        TeleportOutcome::Failed
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum GroundOutcome {
    Ready(f32),
    Wait,
    Reassert,
    TimedOut,
}

fn decide_ground_outcome(
    ground: Option<f32>,
    ground_elapsed: Duration,
    total_elapsed: Duration,
) -> GroundOutcome {
    if let Some(z) = ground {
        GroundOutcome::Ready(z)
    } else if total_elapsed >= CORNER_WAIT {
        GroundOutcome::TimedOut
    } else if ground_elapsed >= GROUND_REASSERT
        && total_elapsed + TELEPORT_RETRY_DELAY < CORNER_WAIT
    {
        GroundOutcome::Reassert
    } else {
        GroundOutcome::Wait
    }
}

fn settled_ground(
    elapsed: Duration,
    probe: impl FnOnce() -> Step<Option<f32>>,
) -> Step<Option<f32>> {
    if elapsed < POST_TELEPORT_SETTLE {
        Ok(None)
    } else {
        probe()
    }
}

static PRESENTS: OnceLock<fn() -> u64> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();
static TELEPORTING: AtomicBool = AtomicBool::new(false);
static MOVER: Mutex<Option<Entity>> = Mutex::new(None);

pub fn camera_nudge() -> bool {
    !DONE.load(Ordering::Acquire)
        && START
            .get()
            .is_some_and(|t| t.elapsed().as_millis() % 10_000 < 200)
}

fn presents() -> u64 {
    PRESENTS.get().map_or(0, |sample| sample())
}

static DONE: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<Option<Driver>> = Mutex::new(None);
static SETUP_BEGAN: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
pub(crate) struct RouteError(String);
impl std::fmt::Display for RouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
pub(crate) type Step<T> = Result<T, RouteError>;

fn call(n: &Natives<'_>, native: Native, args: &[u64]) -> Step<[u64; 16]> {
    let retc = match native {
        Native::PlayerPedId | Native::GetEntityCoords | Native::GetVehiclePedIsUsing => 2,
        Native::GetGroundZ
        | Native::GetGameTimer
        | Native::CreateVehicle
        | Native::IsPlayerTeleportActive
        | Native::UpdatePlayerTeleport
        | Native::HasCollisionLoadedAroundEntity => 1,
        _ => 0,
    };
    let mut cells = Cells([0; 16]);
    cells
        .0
        .get_mut(..args.len())
        .ok_or_else(|| RouteError("too many native argument cells".into()))?
        .copy_from_slice(args);
    Ok(n.call(native, &mut cells, args.len(), retc).0)
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Entity([u64; 2]);

impl Entity {
    fn valid(self) -> bool {
        self.0 != [0, 0]
    }
}

fn f(v: f32) -> u64 {
    u64::from(v.to_bits())
}

fn int(v: i32) -> u64 {
    u64::from(v as u32)
}

fn flag(v: bool) -> u64 {
    u64::from(v)
}

fn vector(x: f32, y: f32, z: f32) -> [u64; 2] {
    [f(x) | f(y) << 32, f(z)]
}

fn cells_of(parts: &[&[u64]]) -> Vec<u64> {
    parts.concat()
}

pub(crate) const fn joaat(name: &[u8]) -> u32 {
    let mut h = 0u32;
    let mut i = 0;
    while i < name.len() {
        h = h.wrapping_add(name[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

fn player(n: &Natives<'_>) -> Step<Entity> {
    let r = call(n, Native::PlayerPedId, &[])?;
    Ok(Entity([r[0], r[1]]))
}

fn coords(n: &Natives<'_>, e: Entity) -> Step<(f32, f32, f32)> {
    let r = call(n, Native::GetEntityCoords, &[e.0[0], e.0[1], 0])?;
    Ok((
        f32::from_bits(r[0] as u32),
        f32::from_bits((r[0] >> 32) as u32),
        f32::from_bits(r[1] as u32),
    ))
}

fn ground_z(n: &Natives<'_>, x: f32, y: f32) -> Step<Option<f32>> {
    let mut z = 0f32;
    #[repr(align(16))]
    struct Normal([f32; 4]);
    let mut normal = Normal([0.; 4]);
    let v = vector(x, y, 1000.0);
    let r = call(
        n,
        Native::GetGroundZ,
        &[
            v[0],
            v[1],
            &mut z as *mut f32 as u64,
            normal.0.as_mut_ptr() as u64,
        ],
    )?;
    Ok((r[0] & 0xff != 0).then_some(z))
}

fn set_invincible(n: &Natives<'_>, e: Entity) -> Step<()> {
    call(
        n,
        Native::SetEntityInvincible,
        &[e.0[0], e.0[1], flag(true)],
    )
    .map(drop)
}

fn freeze(n: &Natives<'_>, e: Entity, on: bool) -> Step<()> {
    call(n, Native::FreezeEntityPosition, &[e.0[0], e.0[1], flag(on)]).map(drop)
}

fn collision_loaded(n: &Natives<'_>, e: Entity) -> Step<bool> {
    let r = call(n, Native::HasCollisionLoadedAroundEntity, &[e.0[0], e.0[1]])?;
    Ok(r[0] & 0xff != 0)
}

fn teleport(n: &Natives<'_>, e: Entity, x: f32, y: f32, z: f32) -> Step<()> {
    let v = vector(x, y, z);
    // The no-offset form is the one the flight moves with; `SET_ENTITY_COORDS`
    // could leave the player at its spawn point in xmem.
    call(
        n,
        Native::SetEntityCoordsNoOffset,
        &cells_of(&[&e.0, &v, &[0, 0, 0, f(0.0)]]),
    )
    .map(drop)
}

fn vehicle_of(n: &Natives<'_>, ped: Entity) -> Step<Entity> {
    let r = call(n, Native::GetVehiclePedIsUsing, &[ped.0[0], ped.0[1], 0])?;
    Ok(Entity([r[0], r[1]]))
}

fn seat(n: &Natives<'_>, ped: Entity, vehicle: Entity) -> Step<()> {
    call(
        n,
        Native::SetPedIntoVehicle,
        &[ped.0[0], ped.0[1], vehicle.0[0], vehicle.0[1], int(-1)],
    )
    .map(drop)
}

/// Keep the weather and wanted level fixed for the benchmark.
fn weather_and_wanted(n: &Natives<'_>) -> Step<()> {
    // instant, and held until CLEAR_WEATHER_TYPE_PERSIST
    call(
        n,
        Native::SetWeatherType,
        &[
            u64::from(joaat(b"sunny")),
            flag(true),
            flag(true),
            flag(false),
            f(0.0),
            flag(false),
            flag(false),
        ],
    )?;
    // No police: a chase (the flight and the spawned car can draw one) would
    // make every run different.
    call(n, Native::SetMaxWantedLevel, &[int(0)])?;
    tracing::info!("bench route: weather sunny (held), no wanted level");
    Ok(())
}


fn read<T: Copy>(at: u64) -> Option<T> {
    let mut value = std::mem::MaybeUninit::<T>::zeroed();
    // SAFETY: the zeroed bytes of a `T` of ours; the values read are integers.
    let bytes =
        unsafe { std::slice::from_raw_parts_mut(value.as_mut_ptr().cast::<u8>(), size_of::<T>()) };
    // SAFETY: every byte of `value` was written, zero or read.
    read_bytes(at, bytes).then(|| unsafe { value.assume_init() })
}

fn read_bytes(at: u64, out: &mut [u8]) -> bool {
    crate::title_read::read(at, out)
}

/// The title's live VM frame. At +3de23a8h the frame builder writes the
/// current frame into thread+48h; +3de23c5h stores its program at frame+8h.
/// These fields are populated before this hook at the outermost interpreter entry.
pub(crate) fn current_program(n: &Natives<'_>) -> Step<u64> {
    let at = n.script_thread() as u64 + 0x48;
    let frame = read::<u64>(at).ok_or_else(|| {
        RouteError(format!(
            "the thread's frame field at {at:#x} is not readable"
        ))
    })?;
    if frame == 0 {
        return Err(RouteError("the thread has no live VM frame".into()));
    }
    let at = frame.wrapping_add(8);
    let program = read::<u64>(at).ok_or_else(|| {
        RouteError(format!(
            "the live VM frame's program field at {at:#x} is not readable"
        ))
    })?;
    if program == 0 {
        return Err(RouteError("the live VM frame has no script program".into()));
    }
    Ok(program)
}

/// The calling program's token for a task type: its type ranges are 24-byte
/// entries {module, ?, first token, end} at program +0x148 (count at
/// +0x144); a module's 136-byte type records are at [module + 0x30], the
/// type's hash at +0x10 of each.
fn token_for(n: &Natives<'_>, type_hash: u64) -> Step<(u64, u32)> {
    let program = current_program(n)?;
    find_token(program, type_hash).map(|token| (program, token))
}

pub(crate) fn vehicle_task_token(program: u64) -> Step<u32> {
    find_token(program, VEHICLE_TASK)
}

fn find_token(program: u64, type_hash: u64) -> Step<u32> {
    let none = || {
        RouteError(format!(
            "no vehicle task type in script program {program:#x}"
        ))
    };
    let table = read::<u64>(program + 0x148).ok_or_else(none)?;
    let count = read::<u32>(program + 0x144).ok_or_else(none)?;
    let mut records = vec![0u8; 136 * 4096];
    for i in 0..count.min(64) {
        let entry = table + u64::from(i) * 24;
        let (Some(module), Some(first), Some(end)) = (
            read::<u64>(entry),
            read::<u32>(entry + 16),
            read::<u32>(entry + 20),
        ) else {
            continue;
        };
        let Some(recs) = read::<u64>(module + 0x30) else {
            continue;
        };
        let mut at = first;
        while at < end {
            let n = (end - at).min(4096);
            let buf = &mut records[..n as usize * 136];
            if !read_bytes(recs + u64::from(at - first) * 136, buf) {
                break;
            }
            if let Some(k) = buf
                .as_chunks::<136>().0.iter()
                .position(|r| r[0x10..0x18] == type_hash.to_le_bytes())
            {
                return Ok(at + k as u32);
            }
            at += n;
        }
    }
    Err(none())
}

/// Where a strong handle points now (the GC moves objects): [block +
/// 0x1470] -> [+0x1610] + slot * [+0x161C], each slot `object | 1 << 56`.
fn resolve_strong(handle: u32) -> Option<u64> {
    let context = read::<u64>(crate::title_tls::title_block()? as u64 + 0x1470)?;
    let slots = read::<u64>(context + 0x1610)?;
    let stride = read::<u32>(context + 0x161c)?;
    let v = read::<u64>(slots + u64::from((handle >> 4) & 0xff_ffff) * u64::from(stride))?;
    Some(v & 0x00ff_ffff_ffff_ffff)
}

/// The elected thread can enter a different program after setup. A type token
/// is local to its program, so look it up on the tick that calls CreateVehicle.
struct SpawnTokenWait {
    since: Instant,
    next_probe: Instant,
}

impl SpawnTokenWait {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            next_probe: now,
        }
    }

    fn poll<T>(
        &mut self,
        now: Instant,
        resolve: impl FnOnce() -> Step<(u64, u32)>,
        create: impl FnOnce(u64, u32) -> Step<T>,
    ) -> Step<Option<T>> {
        if now.duration_since(self.since) >= SPAWN_WAIT {
            return Err(RouteError(format!(
                "no live vehicle task type for {} s",
                SPAWN_WAIT.as_secs()
            )));
        }
        if now < self.next_probe {
            return Ok(None);
        }
        match resolve() {
            Ok((program, token)) => create(program, token).map(Some),
            Err(error) => {
                if self.next_probe == self.since {
                    tracing::info!(%error, "bench route: waiting for a live vehicle task type");
                }
                // A missing type otherwise scans the entire table every tick.
                self.next_probe = now + Duration::from_millis(250);
                Ok(None)
            }
        }
    }
}

fn create_at_corner(n: &Natives<'_>, mut wait: SpawnTokenWait, ground: f32) -> Step<Phase> {
    let (x, y) = DOWNTOWN_CORNER;
    let spawning = wait.poll(
        Instant::now(),
        || token_for(n, VEHICLE_TASK),
        |program, token| {
            tracing::info!(
                program = format_args!("{program:#x}"),
                token = format_args!("{token:#x}"),
                "bench route: creating the Blista"
            );
            spawn_vehicle(n, BLISTA, [x, y, ground + 0.5], 0.0, token)
        },
    )?;
    Ok(match spawning {
        Some(task) => Phase::FlySpawn(task, ground),
        None => Phase::FlyCreate(wait, ground),
    })
}

pub(crate) struct Spawning {
    holder: Option<Box<[u64; 4]>>,
    since: Instant,
    released: bool,
}

impl Drop for Spawning {
    fn drop(&mut self) {
        if !self.released {
            // A task still running stays held: releasing it corrupts the
            // heap, and the helper may still refer to the holder, so keep
            // both alive (a small leak) rather than free the box.
            if let Some(holder) = self.holder.take() {
                Box::leak(holder);
            }
        }
    }
}

pub(crate) fn spawn_vehicle(
    n: &Natives<'_>,
    model: u64,
    [x, y, z]: [f32; 3],
    heading: f32,
    token: u32,
) -> Step<Spawning> {
    // The 96-byte block as the title's own calls fill it: model at +0x00, no
    // setup (-1) at +0x1C, position at +0x20, heading at +0x30, flags
    // 0x10100 at +0x38, -1.0f at +0x54; then the cancel token (0) and the
    // type token.
    let p = vector(x, y, z);
    let mut cells = [0u64; 14];
    cells[0] = model;
    cells[3] = 0xffff_ffff << 32;
    cells[4] = p[0];
    cells[5] = p[1];
    cells[6] = f(heading);
    cells[7] = 0x10100;
    cells[10] = 0xbf80_0000_0000_0000;
    cells[13] = u64::from(token);
    let task = call(n, Native::CreateVehicle, &cells)?[0];
    let mut holder = Box::new([0u64; 4]);
    if !read_bytes(task, &mut [0u8; 0x40]) {
        return Err(RouteError("the vehicle create native gave no task".into()));
    }
    // SAFETY: checked helper, live task from the create native, and a holder of ours.
    let pin: extern "win64" fn(*mut u64, u64) =
        unsafe { std::mem::transmute(n.title_base() + PIN) };
    pin(holder.as_mut_ptr(), task);
    if holder[0] as u32 == 0 {
        return Err(RouteError(
            "the vehicle create task could not be held".into(),
        ));
    }
    Ok(Spawning {
        holder: Some(holder),
        since: Instant::now(),
        released: false,
    })
}

impl Spawning {
    /// The vehicle, once made. Task layout: status byte +0x12 (5 done),
    /// +0x20 error (0 when none), +0x28 the entity reference.
    pub(crate) fn poll(&mut self, n: &Natives<'_>) -> Step<Option<Entity>> {
        let mut q = [0u64; 8];
        let done = self
            .holder
            .as_ref()
            .and_then(|holder| resolve_strong(holder[0] as u32))
            .is_some_and(|at| {
                // SAFETY: plain bytes; the array is ours.
                let bytes =
                    unsafe { std::slice::from_raw_parts_mut(q.as_mut_ptr().cast::<u8>(), 64) };
                read_bytes(at, bytes) && (q[2] >> 16) & 0xff == 5
            });
        if !done {
            if self.since.elapsed() > SPAWN_WAIT {
                return Err(RouteError(format!(
                    "the vehicle was not made in {} s",
                    SPAWN_WAIT.as_secs()
                )));
            }
            return Ok(None);
        }
        let Some(holder) = self.holder.as_mut() else {
            return Err(RouteError("the vehicle create task lost its holder".into()));
        };
        // SAFETY: checked helper and live holder, and the task's status is done.
        let unpin: extern "win64" fn(*mut u64, u64) =
            unsafe { std::mem::transmute(n.title_base() + UNPIN) };
        unpin(holder.as_mut_ptr(), 0);
        self.released = true;
        if q[4] != 0 {
            return Err(RouteError("the title refused the vehicle".into()));
        }
        let vehicle = Entity([q[5], q[6]]);
        if !vehicle.valid() {
            return Err(RouteError("the vehicle create gave none".into()));
        }
        Ok(Some(vehicle))
    }
}


enum Phase {
    WaitPlayer,
    Settle {
        since: Instant,
        ticks: u32,
    },
    Setup,
    FlyTeleport {
        corner_since: Instant,
        teleport_since: Instant,
        ticks: u32,
        attempt: u32,
    },
    FlyRetry {
        corner_since: Instant,
        resume_at: Instant,
        attempt: u32,
    },
    FlyGround {
        corner_since: Instant,
        ground_since: Instant,
        attempt: u32,
    },
    FlyCreate(SpawnTokenWait, f32),
    FlySpawn(Spawning, f32),
    Fly(Flight),
    Stopped,
}

struct Flight {
    mover: Entity,
    start: Option<i64>,
    logged: u64,
}

struct Driver {
    phase: Phase,
    chosen: Option<(i64, i64, Instant)>,
    election: Option<(i64, Vec<(i64, i64, i64)>)>,
    started: bool,
    thread_lost: bool,
    qualified: HashMap<u32, (usize, bool)>,
    election_started: Option<Instant>,
}

impl Driver {
    fn new() -> Driver {
        Driver {
            phase: Phase::WaitPlayer,
            chosen: None,
            election: None,
            started: false,
            thread_lost: false,
            qualified: HashMap::new(),
            election_started: None,
        }
    }

    fn elected(&mut self, frame: i64, thread: i64, eligible: bool, now: Instant) -> bool {
        if let Some((id, seen, at)) = self.chosen {
            if thread == id {
                self.chosen = Some((id, frame, now));
                return true;
            }
            if frame - seen < LOST_FRAMES || now.duration_since(at) < LOST_TIME {
                return false;
            }
            if self.started || SETUP_BEGAN.load(Ordering::Relaxed) {
                self.thread_lost = true;
                return false;
            }
            tracing::info!(
                thread = id,
                "bench route: the title script thread stopped; electing another"
            );
            self.chosen = None;
            self.election_started = None;
        }
        if !eligible {
            return false;
        }
        let (start, seen) = self.election.get_or_insert_with(|| (frame, Vec::new()));
        match seen.iter_mut().find(|s| s.0 == thread) {
            Some(s) if s.2 != frame => {
                s.1 += 1;
                s.2 = frame;
            }
            Some(_) => {}
            None => seen.push((thread, 1, frame)),
        }
        if frame - *start < ELECT_FRAMES {
            return false;
        }
        let best = seen
            .iter()
            .max_by(|x, y| x.1.cmp(&y.1).then(y.0.cmp(&x.0)))
            .map(|s| (s.0, s.1));
        let span = frame - *start;
        let threads = seen.len();
        self.election = None;
        let Some((id, frames)) = best else {
            return false;
        };
        self.chosen = Some((id, frame, now));
        tracing::info!(
            thread = id,
            frames,
            of = span,
            threads,
            "bench route: runs in this title script thread"
        );
        id == thread
    }

    fn step(&mut self, n: &Natives<'_>) -> Step<()> {
        let phase = std::mem::replace(&mut self.phase, Phase::Stopped);
        self.phase = match phase {
            Phase::WaitPlayer => {
                if player(n)?.valid() {
                    tracing::info!(
                        "bench route: the player is in the world; setup starts in {} s (min {} ticks)",
                        SETTLE.as_secs(),
                        SETTLE_MIN_TICKS
                    );
                    Phase::Settle {
                        since: Instant::now(),
                        ticks: 0,
                    }
                } else {
                    Phase::WaitPlayer
                }
            }
            Phase::Settle { since, ticks } => {
                let next_ticks = ticks.saturating_add(1);
                if settle_ready(since.elapsed(), next_ticks) {
                    tracing::info!(
                        elapsed_ms = since.elapsed().as_millis() as u64,
                        ticks = next_ticks,
                        "bench route: settle gate passed"
                    );
                    Phase::Setup
                } else {
                    Phase::Settle {
                        since,
                        ticks: next_ticks,
                    }
                }
            }
            Phase::Setup => self.setup(n)?,
            Phase::FlyTeleport {
                corner_since,
                teleport_since,
                ticks,
                attempt,
            } => {
                let (x, y) = DOWNTOWN_CORNER;
                if teleport_since.elapsed() > TELEPORT_WAIT || corner_since.elapsed() > CORNER_WAIT
                {
                    return Err(RouteError(
                        "the engine teleport to the corner timed out".into(),
                    ));
                }
                if ticks < 3 || call(n, Native::IsPlayerTeleportActive, &[])?[0] & 0xff != 0 {
                    Phase::FlyTeleport {
                        corner_since,
                        teleport_since,
                        ticks: ticks + 1,
                        attempt,
                    }
                } else {
                    let done = call(n, Native::UpdatePlayerTeleport, &[0])?[0] & 0xff != 0;
                    TELEPORTING.store(false, Ordering::Relaxed);
                    let me = player(n)?;
                    let (px, py, pz) = coords(n, me)?;
                    let reached = corner_reached(me.valid(), (px, py, pz), (x, y));
                    tracing::info!(
                        px,
                        py,
                        pz,
                        done,
                        attempt,
                        elapsed_ms = teleport_since.elapsed().as_millis() as u64,
                        "bench route: engine teleport ended"
                    );
                    match decide_teleport_outcome(reached, corner_since.elapsed()) {
                        TeleportOutcome::Reached => {
                            freeze(n, me, true)?;
                            Phase::FlyGround {
                                corner_since,
                                ground_since: Instant::now(),
                                attempt,
                            }
                        }
                        TeleportOutcome::Retry => {
                            let dist = (px - x).hypot(py - y);
                            tracing::info!(
                                attempt,
                                dist,
                                total_ms = corner_since.elapsed().as_millis() as u64,
                                "bench route: teleport did not reach corner (switch-in active?); retrying"
                            );
                            if me.valid() {
                                freeze(n, me, false)?;
                            }
                            Phase::FlyRetry {
                                corner_since,
                                resume_at: Instant::now() + TELEPORT_RETRY_DELAY,
                                attempt: attempt + 1,
                            }
                        }
                        TeleportOutcome::Failed => {
                            return Err(RouteError(
                                "the player's position did not reach the corner".into(),
                            ));
                        }
                    }
                }
            }
            Phase::FlyRetry {
                corner_since,
                resume_at,
                attempt,
            } => {
                if corner_since.elapsed() > CORNER_WAIT {
                    return Err(RouteError(format!(
                        "the ground at the corner did not load in {} s",
                        CORNER_WAIT.as_secs()
                    )));
                }
                if Instant::now() < resume_at {
                    Phase::FlyRetry {
                        corner_since,
                        resume_at,
                        attempt,
                    }
                } else {
                    let me = player(n)?;
                    if !me.valid() {
                        Phase::FlyRetry {
                            corner_since,
                            resume_at: Instant::now() + Duration::from_millis(250),
                            attempt,
                        }
                    } else {
                        set_invincible(n, me)?;
                        start_corner_teleport(n, me, corner_since, attempt)?
                    }
                }
            }
            Phase::FlyGround {
                corner_since,
                ground_since,
                attempt,
            } => {
                let (x, y) = DOWNTOWN_CORNER;
                let v = vector(x, y, COLLISION_QUERY_Z);
                call(n, Native::RequestCollisionAtCoord, &[v[0], v[1]])?;
                let ground = settled_ground(ground_since.elapsed(), || ground_z(n, x, y))?;
                match decide_ground_outcome(ground, ground_since.elapsed(), corner_since.elapsed())
                {
                    GroundOutcome::Ready(z) => {
                        tracing::info!(
                            attempt,
                            elapsed_ms = ground_since.elapsed().as_millis() as u64,
                            total_ms = corner_since.elapsed().as_millis() as u64,
                            "bench route: corner ground ready"
                        );
                        let me = player(n)?;
                        teleport(n, me, x + 3.0, y, z + 1.0)?;
                        freeze(n, me, false)?;
                        create_at_corner(n, SpawnTokenWait::new(Instant::now()), z)?
                    }
                    GroundOutcome::Reassert => {
                        let me = player(n)?;
                        let (px, py, pz) = coords(n, me)?;
                        let collision = if me.valid() {
                            collision_loaded(n, me)?
                        } else {
                            false
                        };
                        tracing::info!(
                            attempt,
                            ground_ms = ground_since.elapsed().as_millis() as u64,
                            total_ms = corner_since.elapsed().as_millis() as u64,
                            px,
                            py,
                            pz,
                            collision,
                            "bench route: corner ground not ready; unfreezing and re-asserting engine teleport"
                        );
                        if me.valid() {
                            freeze(n, me, false)?;
                        }
                        Phase::FlyRetry {
                            corner_since,
                            resume_at: Instant::now() + TELEPORT_RETRY_DELAY,
                            attempt: attempt + 1,
                        }
                    }
                    GroundOutcome::TimedOut => {
                        return Err(RouteError(format!(
                            "the ground at the corner did not load in {} s",
                            CORNER_WAIT.as_secs()
                        )));
                    }
                    GroundOutcome::Wait => Phase::FlyGround {
                        corner_since,
                        ground_since,
                        attempt,
                    },
                }
            }
            Phase::FlyCreate(wait, ground) => create_at_corner(n, wait, ground)?,
            Phase::FlySpawn(mut spawning, ground) => {
                let me = player(n)?;
                match spawning.poll(n)? {
                    None => Phase::FlySpawn(spawning, ground),
                    Some(car) => {
                        seat(n, me, car)?;
                        let flight = start_flight(n, car)?;
                        self.started = true;
                        Phase::Fly(flight)
                    }
                }
            }
            Phase::Fly(mut flight) => {
                if flight.step(n)? {
                    cleanup(n);
                    DONE.store(true, Ordering::Release);
                    super::stretch_end();
                    tracing::info!(presents = presents(), "bench route: downtown: lap done");
                    crate::route::ended(crate::route::End::Done);
                    Phase::Stopped
                } else {
                    Phase::Fly(flight)
                }
            }
            Phase::Stopped => Phase::Stopped,
        };
        Ok(())
    }

    fn setup(&mut self, n: &Natives<'_>) -> Step<Phase> {
        let (program, token) = token_for(n, VEHICLE_TASK)?;
        SETUP_BEGAN.store(true, Ordering::Relaxed);
        weather_and_wanted(n)?;
        let me = player(n)?;
        set_invincible(n, me)?;
        let (x, y) = DOWNTOWN_CORNER;
        let (px, py, pz) = coords(n, me)?;
        let corner_since = Instant::now();
        tracing::info!(
            px,
            py,
            pz,
            preflight_program = format_args!("{program:#x}"),
            preflight_token = format_args!("{token:#x}"),
            "bench route: downtown: engine teleport to ({x:.0}, {y:.0})"
        );
        start_corner_teleport(n, me, corner_since, 1)
    }
}

fn start_corner_teleport(
    n: &Natives<'_>,
    me: Entity,
    corner_since: Instant,
    attempt: u32,
) -> Step<Phase> {
    let (x, y) = DOWNTOWN_CORNER;
    if attempt > 1 {
        let (px, py, pz) = coords(n, me)?;
        tracing::info!(
            attempt,
            px,
            py,
            pz,
            total_ms = corner_since.elapsed().as_millis() as u64,
            "bench route: downtown: re-asserting engine teleport to ({x:.0}, {y:.0})"
        );
    }
    let v = vector(x, y, DOWNTOWN_HEIGHT);
    call(
        n,
        Native::StartPlayerTeleport,
        &[0, v[0], v[1], f(0.0), 0, 0, 0, 0, 0],
    )?;
    TELEPORTING.store(true, Ordering::Relaxed);
    Ok(Phase::FlyTeleport {
        corner_since,
        teleport_since: Instant::now(),
        ticks: 0,
        attempt,
    })
}

fn start_flight(n: &Natives<'_>, mover: Entity) -> Step<Flight> {
    *MOVER.lock().unwrap_or_else(|e| e.into_inner()) = Some(mover);
    set_invincible(n, mover)?;
    call(
        n,
        Native::SetEntityCollision,
        &[
            mover.0[0],
            mover.0[1],
            flag(false),
            flag(false),
            flag(false),
        ],
    )?;
    freeze(n, mover, true)?;
    // Same one-shot noon setting as the script tour. PAUSE_CLOCK hangs the title.
    call(n, Native::SetClockTime, &[12, 0, 0, 0])?;
    tracing::info!("bench route: downtown: clock set to noon");
    let (x, y) = DOWNTOWN_CORNER;
    tracing::info!(
        presents = presents(),
        "bench route: downtown: start (corner {x:.0} {y:.0}, a path of {} points, {:.0} m high, {:.1} m/s)",
        DOWNTOWN_PATH.len(),
        DOWNTOWN_HEIGHT,
        downtown_speed()
    );
    let _ = START.set(Instant::now());
    Ok(Flight {
        mover,
        start: None,
        logged: u64::MAX,
    })
}

impl Flight {
    fn step(&mut self, n: &Natives<'_>) -> Step<bool> {
        // The lap's time is the title's own (GET_GAME_TIMER, whole ms), not the wall clock: the
        // title's chase camera follows the vehicle on the title's time, and a tick on which the two
        // clocks differ put the vehicle ahead of where the camera expected it and the next one back
        // (at 1000 m and 42 fps more than 20 ms, 0.6 m, every 13 s: #1692).
        let timer = call(n, Native::GetGameTimer, &[])?[0] as u32 as i64;
        let since = timer - *self.start.get_or_insert(timer);
        let t = (since as f32 / 1000.0).min(LAP_SECONDS);
        let ((x, y), heading, laps) = downtown_at(t);
        let z = DOWNTOWN_HEIGHT;
        let p = vector(x, y, z);
        let e = self.mover;
        call(
            n,
            Native::SetEntityCoordsNoOffset,
            &cells_of(&[&e.0, &p, &[0, 0, 0, f(0.0)]]),
        )?;
        call(n, Native::SetEntityHeading, &[e.0[0], e.0[1], f(heading)])?;
        // Rate 0 (what 0x19A22EB794602C16 always asks) makes the title take each new heading as a camera cut and tell the
        // upscaler to reset: 75 % of upscalings on this route. Rate 1 turns the camera the same way without a cut (#2122).
        call(n, Native::SetCamRelative, &[f(downtown_sweep(t)), f(-0.15), f(1.0)])?;
        let bin = (t as u64) / 5;
        if t >= 1.0 && (bin != self.logged || laps != 0) {
            self.logged = bin;
            let me = player(n)?;
            if !me.valid() || !vehicle_of(n, me)?.valid() {
                return Err(RouteError("the player left the flight vehicle".into()));
            }
            let (cx, cy, cz) = coords(n, e)?;
            let (px, py, pz) = coords(n, me)?;
            if ![cx, cy, cz, px, py, pz].iter().all(|v| v.is_finite())
                || (cx - x).hypot(cy - y) > 10.0
                || (cz - z).abs() > 10.0
                || (px - cx).hypot(py - cy) > 15.0
                || (pz - cz).abs() > 15.0
            {
                return Err(RouteError(
                    "the vehicle or player left the flight path".into(),
                ));
            }
            tracing::info!(
                seconds = t,
                x,
                y,
                z,
                cx,
                cy,
                cz,
                px,
                py,
                pz,
                heading_rad = heading,
                presents = presents(),
                "bench route: downtown: sample"
            );
        }
        Ok(laps != 0)
    }
}

pub(crate) fn requested() -> bool {
    crate::settings::settings()
        .script
        .as_ref()
        .is_some_and(|script| script.route == crate::route::Route::Downtown)
}

pub(crate) fn start(sample: fn() -> u64) {
    let _ = PRESENTS.set(sample);
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Driver::new());
}

pub(crate) fn finished() -> bool {
    DONE.load(Ordering::Acquire)
}

pub(crate) fn owns_tick(n: &Natives<'_>, frame: u32, thread_id: u32) -> bool {
    if thread_id == 0 || finished() {
        return false;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(driver) = state.as_mut() else {
        return false;
    };
    let first = driver.election_started.get_or_insert_with(Instant::now);
    let eligible = if driver
        .chosen
        .is_some_and(|(id, ..)| id == i64::from(thread_id))
    {
        true
    } else if let Some((instance, eligible)) = driver.qualified.get(&thread_id)
        && *instance == n.script_thread()
    {
        *eligible
    } else if driver.chosen.is_some() || driver.qualified.len() >= 256 {
        false
    } else {
        let found = token_for(n, VEHICLE_TASK);
        let eligible = found.is_ok();
        match found {
            Ok((_program, token)) => tracing::info!(
                thread = thread_id,
                token,
                "bench route: eligible script thread"
            ),
            Err(e) => {
                tracing::debug!(thread=thread_id, %e, "bench route: ineligible script thread")
            }
        }
        driver
            .qualified
            .insert(thread_id, (n.script_thread(), eligible));
        eligible
    };
    let expired = driver.chosen.is_none() && first.elapsed() > Duration::from_secs(20);
    let owns = driver.elected(i64::from(frame), i64::from(thread_id), eligible, Instant::now());
    if expired && driver.chosen.is_none() {
        driver.phase = Phase::Stopped;
        DONE.store(true, Ordering::Release);
        tracing::warn!(
            threads = driver.qualified.len(),
            "bench route: stopped: no eligible active vehicle script thread"
        );
        crate::route::lost("no eligible active vehicle script thread");
        return false;
    }
    if driver.thread_lost {
        // We cannot release script-owned state from a replacement thread. The
        // harness ends this private title process after the failure.
        driver.phase = Phase::Stopped;
        DONE.store(true, Ordering::Release);
        tracing::warn!("bench route: stopped: the elected script thread ended after setup");
        crate::route::lost("the elected script thread ended after setup");
    }
    owns
}

pub(crate) fn tick(n: &Natives<'_>) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(driver) = state.as_mut() else { return };
    if let Err(e) = driver.step(n) {
        driver.phase = Phase::Stopped;
        DONE.store(true, Ordering::Release);
        tracing::warn!("bench route: stopped: {e}");
        cleanup(n);
        crate::route::lost(e);
    }
}

fn cleanup(n: &Natives<'_>) {
    if !SETUP_BEGAN.load(Ordering::Relaxed) {
        return;
    }
    if TELEPORTING.swap(false, Ordering::Relaxed) {
        let _ = call(n, Native::StopPlayerTeleport, &[]);
    }
    if let Some(e) = MOVER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = call(n, Native::SetEntityCollision, &[e.0[0], e.0[1], 1, 1, 1]);
        let _ = freeze(n, e, false);
    }
    if let Ok(e) = player(n)
        && e.valid()
    {
        let _ = freeze(n, e, false);
    }
}

/// One lap's time on the title's game timer: the speed follows from the path's length. The timer runs behind the wall clock where frames are long (296 s of it in
/// 318 s at 21 fps), so a lap takes longer than this on the wall clock, 332 s there.
const LAP_SECONDS: f32 = 320.0;
const DOWNTOWN_CORNER: (f32, f32) = (-2600.0, -1000.0);
const DOWNTOWN_HEIGHT: f32 = 45.0;
/// The lap's path, (x, y) in metres: a closed curve through these points, about 150 m apart.
const DOWNTOWN_PATH: [(f32, f32); 68] = [
    (-2540.0, -975.0),
    (-2450.0, -998.0),
    (-2300.0, -993.0),
    (-2150.0, -988.0),
    (-2000.0, -979.0),
    (-1850.0, -969.0),
    (-1701.0, -960.0),
    (-1552.0, -947.0),
    (-1402.0, -932.0),
    (-1253.0, -915.0),
    (-1104.0, -897.0),
    (-956.0, -876.0),
    (-806.0, -869.0),
    (-657.0, -858.0),
    (-552.0, -756.0),
    (-459.0, -638.0),
    (-363.0, -522.0),
    (-327.0, -379.0),
    (-331.0, -232.0),
    (-406.0, -102.0),
    (-429.0, 46.0),
    (-428.0, 196.0),
    (-428.0, 345.0),
    (-434.0, 495.0),
    (-442.0, 645.0),
    (-411.0, 791.0),
    (-377.0, 938.0),
    (-362.0, 1086.0),
    (-342.0, 1234.0),
    (-304.0, 1379.0),
    (-271.0, 1526.0),
    (-239.0, 1672.0),
    (-195.0, 1814.0),
    (-113.0, 1939.0),
    (-74.0, 2083.0),
    (-153.0, 2204.0),
    (-299.0, 2233.0),
    (-448.0, 2257.0),
    (-595.0, 2280.0),
    (-744.0, 2303.0),
    (-893.0, 2302.0),
    (-1033.0, 2324.0),
    (-1140.0, 2222.0),
    (-1271.0, 2151.0),
    (-1382.0, 2051.0),
    (-1499.0, 1958.0),
    (-1612.0, 1859.0),
    (-1676.0, 1730.0),
    (-1717.0, 1586.0),
    (-1777.0, 1450.0),
    (-1902.0, 1366.0),
    (-2021.0, 1275.0),
    (-2150.0, 1180.0),
    (-2300.0, 1080.0),
    (-2450.0, 960.0),
    (-2560.0, 820.0),
    (-2600.0, 670.0),
    (-2600.0, 520.0),
    (-2600.0, 370.0),
    (-2600.0, 220.0),
    (-2600.0, 70.0),
    (-2600.0, -80.0),
    (-2600.0, -230.0),
    (-2600.0, -380.0),
    (-2600.0, -530.0),
    (-2600.0, -680.0),
    (-2600.0, -800.0),
    (-2590.0, -900.0),
];
const PATH_STEPS: usize = 128;

fn path_curve(i: usize, u: f32) -> ((f32, f32), (f32, f32)) {
    let n = DOWNTOWN_PATH.len();
    let p = |k: usize| DOWNTOWN_PATH[(i + n + k - 1) % n];
    let (a, b, c, e) = (p(0), p(1), p(2), p(3));
    let curve = |a: f32, b: f32, c: f32, e: f32| {
        let (q, r) = (2.0 * a - 5.0 * b + 4.0 * c - e, 3.0 * b - a - 3.0 * c + e);
        (
            0.5 * (2.0 * b + (c - a) * u + q * u * u + r * u * u * u),
            0.5 * ((c - a) + 2.0 * q * u + 3.0 * r * u * u),
        )
    };
    let ((x, dx), (y, dy)) = (curve(a.0, b.0, c.0, e.0), curve(a.1, b.1, c.1, e.1));
    ((x, y), (dx, dy))
}

fn path_lengths() -> &'static [f32] {
    static LENGTHS: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    LENGTHS.get_or_init(|| {
        let mut lengths = vec![0.0];
        let (mut at, mut before) = (0.0f64, path_curve(0, 0.0).0);
        for step in 1..=DOWNTOWN_PATH.len() * PATH_STEPS {
            let u = (step % PATH_STEPS) as f32 / PATH_STEPS as f32;
            let now = path_curve((step / PATH_STEPS) % DOWNTOWN_PATH.len(), u).0;
            at += f64::from((now.0 - before.0).hypot(now.1 - before.1));
            lengths.push(at as f32);
            before = now;
        }
        lengths
    })
}

fn downtown_speed() -> f32 {
    path_lengths()[DOWNTOWN_PATH.len() * PATH_STEPS] / LAP_SECONDS
}

/// Where the `downtown` flight is `seconds` after it started: (x, y), the heading (the title's:
/// radians, 0 north, counter-clockwise) and the laps completed. The same distance of the path
/// in every second.
fn downtown_at(seconds: f32) -> ((f32, f32), f32, u32) {
    let lengths = path_lengths();
    let lap = lengths[lengths.len() - 1];
    let travelled = seconds.max(0.0) * downtown_speed();
    let d = travelled % lap;
    let step = lengths
        .partition_point(|&l| l <= d)
        .clamp(1, lengths.len() - 1)
        - 1;
    let within = (d - lengths[step]) / (lengths[step + 1] - lengths[step]).max(1e-6);
    let u = ((step % PATH_STEPS) as f32 + within.clamp(0.0, 1.0)) / PATH_STEPS as f32;
    let (at, (dx, dy)) = path_curve(step / PATH_STEPS, u);
    (at, (-dx).atan2(dy), (travelled / lap) as u32)
}

/// The camera's sweep (radians, relative to the heading) `seconds` into the
/// flight: +-60 degrees over a 6 s period.
fn downtown_sweep(seconds: f32) -> f32 {
    (seconds * std::f32::consts::TAU / 6.0).sin() * 60f32.to_radians()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_elected_thread_is_lost_only_when_quiet_for_frames_and_time() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        for (frames, after, lost) in [
            (190, ms(54), false),
            (190, ms(1999), false),
            (190, ms(2000), true),
            (89, ms(5000), false),
            (90, ms(5000), true),
        ] {
            let mut driver = Driver::new();
            driver.started = true;
            driver.chosen = Some((7, 1000, t0));
            assert!(!driver.elected(1000 + frames, 23, true, after));
            assert_eq!(driver.thread_lost, lost, "{frames} frames after {:?}", after - t0);
        }
    }

    #[test]
    fn a_tick_of_the_elected_thread_restarts_both_clocks() {
        let t0 = Instant::now();
        let mut driver = Driver::new();
        driver.started = true;
        driver.chosen = Some((7, 1000, t0));
        assert!(driver.elected(1190, 7, true, t0 + Duration::from_millis(50)));
        assert!(!driver.elected(1300, 23, true, t0 + Duration::from_millis(2010)));
        assert!(!driver.elected(1279, 23, true, t0 + Duration::from_millis(2100)));
        assert!(!driver.thread_lost);
    }

    #[test]
    fn a_thread_lost_before_setup_starts_a_new_election_clock() {
        let t0 = Instant::now();
        let mut driver = Driver::new();
        driver.election_started = Some(t0);
        driver.chosen = Some((7, 1000, t0));
        assert!(!driver.elected(1200, 23, true, t0 + Duration::from_secs(21)));
        assert_eq!(driver.chosen, None);
        assert_eq!(driver.election_started, None);
        assert!(!driver.thread_lost);
    }
}
