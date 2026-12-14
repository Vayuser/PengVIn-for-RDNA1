//! Figure: a pointer at image + [`PLAYER_SLOT`], checked by the first word at [`PLAYER_TYPE`]. Position packed at +0x70: x, y, z floats in a 32 m cell, then the cell x and y as 16-bit ints.
//! The title copies another object's matrix (pointer at +0x38) into the figure about twice a second, so that object is written too. A fall counts from [`BODY_GROUND_FRAME`], kept at the frame now.
//! Every word is read with `process_vm_readv` first (a failed read, not a fault) and written as the title's own code writes it.

use std::time::{Duration, Instant};

const PLAYER_SLOT: usize = 0x74d_b168;
const PLAYER_TYPE: usize = 0x62f_7170;
const POSITION: usize = 0x70;
const SOURCE: usize = 0x38;
const SOURCE_PACKED: usize = 0x80;
const SOURCE_WORLD: usize = 0x90;
/// Physics body `[[figure + BODY_HOLDER] + BODY]`: a per-frame counter and the frame last on the ground (equal on the ground).
const BODY_HOLDER: usize = 0xd8;
const BODY: usize = 0xb0;
const BODY_FRAME: usize = 0x6b8;
const BODY_GROUND_FRAME: usize = 0x6d0;
/// How often the figure is put on: steps under 0.3 m the title took back as drift.
const STEP: Duration = Duration::from_millis(25);
/// A figure this far (metres) from where the previous step put it was moved by the title.
const DIED_OFF: f32 = 100.0;
const WORLD_HELD: Duration = Duration::from_secs(15);
const OFF: f32 = 20.0;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Plan {
    v: [f32; 2],
    up: f32,
    start: Duration,
    length: Duration,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fly {
    plan: FlyPlan,
    #[serde(default)]
    from: FlyFrom,
}

#[derive(Debug, Clone, PartialEq)]
struct FlyPlan {
    text: String,
    plan: Plan,
}

impl serde::Serialize for FlyPlan {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text)
    }
}

impl<'de> serde::Deserialize<'de> for FlyPlan {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(deserializer)?;
        let plan = plan(&text).ok_or_else(|| {
            serde::de::Error::custom(format!("`{text}` is not vx,vy[,up[,start_s[,length_s]]]"))
        })?;
        Ok(Self { text, plan })
    }
}

pengvin_core::bounded!(
    pub struct FlyFrom([f32; 3]) = [-2_139.203, -5_542.176, 5.080_907],
    xyz if xyz.iter().all(|v| v.is_finite()),
    "[x, y, z] in metres"
);

fn plan(text: &str) -> Option<Plan> {
    let parts: Vec<f32> = text
        .split(',')
        .map(|p| p.trim().parse::<f32>().ok().filter(|v| v.is_finite()))
        .collect::<Option<_>>()?;
    if !(2..=5).contains(&parts.len()) {
        return None;
    }
    let start = parts.get(3).copied().unwrap_or(20.0);
    let length = parts.get(4).copied().unwrap_or(30.0);
    if start < 0.0 || length <= 0.0 {
        return None;
    }
    Some(Plan {
        v: [parts[0], parts[1]],
        up: parts.get(2).copied().unwrap_or(40.0),
        start: Duration::from_secs_f32(start),
        length: Duration::from_secs_f32(length),
    })
}

fn split(w: [f32; 3]) -> ([f32; 3], [i16; 2]) {
    let cell = [(w[0] / 32.0).trunc() as i16, (w[1] / 32.0).trunc() as i16];
    (
        [
            w[0] - f32::from(cell[0]) * 32.0,
            w[1] - f32::from(cell[1]) * 32.0,
            w[2],
        ],
        cell,
    )
}

fn cell(b: &[u8; 16]) -> [i16; 2] {
    let h = |i: usize| i16::from_le_bytes(b[i..i + 2].try_into().unwrap());
    [h(12), h(14)]
}

fn unpack(b: &[u8; 16]) -> [f32; 3] {
    let f = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let c = cell(b).map(f32::from);
    [f(0) + c[0] * 32.0, f(4) + c[1] * 32.0, f(8)]
}

fn pack(local: [f32; 3], cell: [i16; 2]) -> [u8; 16] {
    let mut b = [0u8; 16];
    for (i, l) in local.iter().enumerate() {
        b[4 * i..4 * i + 4].copy_from_slice(&l.to_le_bytes());
    }
    b[12..14].copy_from_slice(&cell[0].to_le_bytes());
    b[14..16].copy_from_slice(&cell[1].to_le_bytes());
    b
}

pub(crate) fn start(base: usize) {
    let settings = crate::settings::settings();
    if settings.fly_where
        && pengvin_linux::thread::spawn(
            pengvin_linux::thread::Class::Background,
            "pengvin-fly-where",
            0,
            move || title::where_is(base),
        )
        .is_err()
    {
        tracing::warn!("dev.fly_where: no thread; nothing logged");
    }
    let Some(fly) = &settings.fly else {
        return;
    };
    let (plan, from) = (fly.plan.plan, fly.from.get());
    if pengvin_linux::thread::spawn(
        pengvin_linux::thread::Class::Background,
        "pengvin-fly",
        0,
        move || title::fly(base, plan, from),
    )
    .is_err()
    {
        tracing::warn!("fly: no thread; nothing moved");
        pengvin_loader::route::lost("no thread; nothing moved");
    }
}

mod title {
    use super::*;
    use std::sync::atomic::Ordering;
    use pengvin_loader::keyboard_events::IN_MENU;

    fn read<const N: usize>(at: usize) -> Option<[u8; N]> {
        let mut b = [0u8; N];
        pengvin_loader::title_read::read(at as u64, &mut b).then_some(b)
    }

    fn word(at: usize) -> Option<usize> {
        read::<8>(at).map(|b| u64::from_le_bytes(b) as usize)
    }

    /// Writes `from` at `at` four bytes at a time through the pointer, as the title does (a write watch sees it).
    fn write(at: usize, from: &[u8]) {
        for (i, chunk) in from.as_chunks::<4>().0.iter().enumerate() {
            // SAFETY: `at` was read just before, inside an object the title owns and writes the
            // same way from its own threads; a figure gone since fails the next read.
            unsafe {
                std::ptr::write_volatile(
                    (at + 4 * i) as *mut u32,
                    u32::from_le_bytes(*chunk),
                )
            };
        }
    }

    /// Image offset of the camera matrix: three rows of four floats, then the packed position as the figure has.
    const CAMERA: usize = 0xa02_cf40;
    const ROWS: usize = 0x40;

    fn rows(at: usize) -> Option<[[f32; 3]; 3]> {
        let b = read::<48>(at)?;
        let f = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        Some([0, 16, 32].map(|r| [f(r), f(r + 4), f(r + 8)]))
    }

    pub(super) fn where_is(base: usize) {
        let yaw = |r: [f32; 3]| r[1].atan2(r[0]).to_degrees();
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let Some(figure) = figure(base) else {
                continue;
            };
            let (Some(at), Some(fig)) = (
                read::<16>(figure + POSITION).map(|b| unpack(&b)),
                rows(figure + ROWS),
            ) else {
                continue;
            };
            let cam = rows(base + CAMERA);
            let cam_at = read::<16>(base + CAMERA + 0x30).map(|b| unpack(&b));
            tracing::info!(x = at[0], y = at[1], z = at[2], figure_yaw = yaw(fig[1]), figure_rows = ?fig,
                camera_yaw = ?cam.map(|c| yaw(c[1])), camera_rows = ?cam, camera_at = ?cam_at,
                presents = pengvin_gpu::presents(), "dev.fly_where: the figure");
        }
    }

    fn figure(base: usize) -> Option<usize> {
        let figure = word(base + PLAYER_SLOT)?;
        (figure > 0x10000 && word(figure)? == base + PLAYER_TYPE).then_some(figure)
    }

    fn hold_on_ground(figure: usize) -> bool {
        let Some(body) = word(figure + BODY_HOLDER)
            .filter(|&h| h > 0x10000)
            .and_then(|h| word(h + BODY))
            .filter(|&b| b > 0x10000)
        else {
            return false;
        };
        let int = |at| read::<4>(at).map(i32::from_le_bytes);
        let (Some(frame), Some(ground)) = (int(body + BODY_FRAME), int(body + BODY_GROUND_FRAME))
        else {
            return false;
        };
        if frame > 0 && (0..frame).contains(&ground) && frame - ground < 1_000_000 {
            write(body + BODY_GROUND_FRAME, &frame.to_le_bytes());
            return true;
        }
        false
    }

    /// Puts the figure and the object it is put back from at `w`.
    fn place(figure: usize, w: [f32; 3]) -> bool {
        let (local, cell) = split(w);
        let packed = pack(local, cell);
        write(figure + POSITION, &packed);
        let held = hold_on_ground(figure);
        if let Some(source) = word(figure + SOURCE).filter(|&s| s > 0x10000)
            && read::<16>(source + SOURCE_PACKED).is_some()
        {
            let mut plain = [0u8; 12];
            for (i, v) in w.iter().enumerate() {
                plain[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
            }
            write(source + SOURCE_PACKED, &packed);
            write(source + SOURCE_WORLD, &plain);
        }
        held
    }

    /// The world is there once the title stayed out of its menu for [`WORLD_HELD`] with the same figure in the slot: boot and load flip the menu context more than once.
    fn world(base: usize) -> usize {
        let (mut since, mut seen) = (None::<Instant>, None::<usize>);
        loop {
            let now = Instant::now();
            let found = if IN_MENU.load(Ordering::Relaxed) {
                None
            } else {
                figure(base)
            };
            if found.is_none() || found != seen {
                (since, seen) = (found.map(|_| now), found);
            } else if let (Some(at), Some(figure)) = (since, seen)
                && now.duration_since(at) >= WORLD_HELD
            {
                return figure;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn seen(figure: usize) {
        let presents = pengvin_gpu::presents();
        match read::<16>(figure + POSITION) {
            Some(b) => {
                let ([x, y, z], [cell_x, cell_y]) = (unpack(&b), cell(&b));
                tracing::info!(
                    x,
                    y,
                    z,
                    cell_x,
                    cell_y,
                    presents,
                    "fly: the world is there; the figure stands where the title put it"
                );
            }
            None => tracing::warn!(
                presents,
                "fly: the world is there; the figure's position could not be read"
            ),
        }
    }

    pub(super) fn fly(base: usize, plan: Plan, start: [f32; 3]) {
        let z = start[2] + plan.up;
        // Held 2 s at the start while the place loads: a figure that goes meanwhile was not the world's yet.
        let figure = 'world: loop {
            let figure = world(base);
            seen(figure);
            std::thread::sleep(plan.start);
            let held = Instant::now();
            while held.elapsed() < Duration::from_secs(2) {
                if word(figure) != Some(base + PLAYER_TYPE) {
                    tracing::info!(
                        "fly: the figure went before the flight; waiting for the world again"
                    );
                    continue 'world;
                }
                place(figure, [start[0], start[1], z]);
                std::thread::sleep(STEP);
            }
            break figure;
        };
        tracing::info!(v = ?plan.v, up = plan.up, seconds = plan.length.as_secs_f32(), from = ?start,
            presents = pengvin_gpu::presents(), "fly: moving the player's figure");
        let began = Instant::now();
        let (mut logged, mut away, mut holds) = (began, None::<Instant>, 0u64);
        let mut target = [start[0], start[1], z];
        loop {
            std::thread::sleep(STEP);
            let now = Instant::now();
            let t = now.duration_since(began);
            if word(figure) != Some(base + PLAYER_TYPE) {
                tracing::warn!(
                    presents = pengvin_gpu::presents(),
                    "fly: the player's figure went away; fly ended"
                );
                pengvin_loader::route::lost("the player's figure went away");
                return;
            }
            let Some(at) = read::<16>(figure + POSITION).map(|b| unpack(&b)) else {
                continue;
            };
            let off = (at[0] - target[0]).hypot(at[1] - target[1]);
            if off > DIED_OFF {
                tracing::warn!(
                    x = at[0],
                    y = at[1],
                    z = at[2],
                    off,
                    seconds = t.as_secs_f32(),
                    presents = pengvin_gpu::presents(),
                    "fly: fly died; fly ended"
                );
                pengvin_loader::route::lost("fly died");
                return;
            }
            if off > OFF {
                if away.get_or_insert(now).elapsed() >= Duration::from_secs(1) {
                    tracing::warn!(
                        x = at[0],
                        y = at[1],
                        off,
                        seconds = t.as_secs_f32(),
                        presents = pengvin_gpu::presents(),
                        "fly: fly off the path; fly ended"
                    );
                    pengvin_loader::route::lost("fly off the path");
                    return;
                }
            } else {
                away = None;
            }
            if t >= plan.length {
                pengvin_gpu::close_compile_window();
                crate::modules::audio::census::log();
                tracing::info!(
                    x = at[0],
                    y = at[1],
                    holds,
                    presents = pengvin_gpu::presents(),
                    "fly: fly done"
                );
                pengvin_loader::route::ended(pengvin_loader::route::End::Done);
                return;
            }
            let s = t.as_secs_f32();
            target = [start[0] + plan.v[0] * s, start[1] + plan.v[1] * s, z];
            holds += u64::from(place(figure, target));
            if now.duration_since(logged) >= Duration::from_secs(5) {
                logged = now;
                tracing::info!(x = target[0], y = target[1], z, "fly: the figure");
            }
        }
    }
}
