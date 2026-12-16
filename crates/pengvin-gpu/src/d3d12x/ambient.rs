//! What the title's light buffers may hold, after the passes of the reference project (Leonida_v540,
//! `d3d12/crates/leonida-gpu/src/ambient.rs`).
//!
//! The title keeps the reflections of the frames before (`CS_UpdateHistory`), the light its air
//! scatters (`CS_AccumulateLocalLightInscatteringVolume`) and the light of its transparent surfaces
//! and particles (`CS_SpatialFilterAlpha`). A ray of its own that finds nothing leaves the sky's
//! light in them, so indoors a face's hair and eyes shine as if it stood outdoors and the dust of
//! the air is lit like snow. Right after each of those programs has run, its buffer is bounded by a
//! multiple of the light around: the mean of the light the visible surfaces send out
//! (`CS_CacheScreenSpaceRadiance`), kept in 64 x 36 cells. A reflection is pulled towards grey
//! first where one of its colours is more than twice as strong as its light (nothing the scene
//! lights does that; the sky of a miss and a stale history do).
//!
//! The diffuse light is the same story (`CS_ScreenProbes_TemporalResolve`): without good rays the
//! probes leave the sky's light indoors and, in tiles of the picture, what their memory held. Right
//! after that program the light is raised to an estimate, worked out from the frame: the cells' light
//! about every point, as a mean and a direction (first-order harmonics at 160 x 90 points), and what
//! the program left counts as far as it can be true: no more than a multiple of the estimate's light.
//!
//! The programs are known by their names in the title's shader containers, which a thread of our own
//! reads once (`start`); until it has, no dispatch is followed. The buffer of a role is the image at
//! the place of its program's descriptor table where the reference measured it: the title's own
//! record of the texture (a T#) as it lies in the heap, which the passes hand to the card as the
//! title's shaders do (`ambient::spv`).
//!
//! `PENGVIN_AMBIENT=<reflections>,<air>,<alpha>[,<light>[,<most>]]`: the first three, the caps as
//! multiples of the light around; the fourth, the share of the estimate the diffuse light is raised
//! to (0: the title's own; below zero: the light is only bounded by the estimate, its size the level);
//! the fifth, the most the title's own diffuse light may keep of the estimate's light (the
//! reference's launcher: `0.5,1.5,4,0.8,2`; with the title's rays finding something: `0.5,1.5,4,-1,2`). Unset, `off` or all `0`: nothing
//! runs.
//!
//! `PENGVIN_AMBIENT_V2` (unset or any value but `0`: the v2 stand-in ported from the reference;
//! `0`: the paths above, byte for byte): a field the csv omits takes the reference's no-ray
//! defaults, the air `1.0` and the alpha `0.5` (with the host's structures standing in: `0` and
//! `1`; a field given, `0` included, is the user's, and one that does not parse is `0`).
//! `PENGVIN_AMBIENT_SPECULAR=<share>[,<sky>]`: a reflection brighter than its cap (the sky a miss
//! leaves indoors) takes `share` of the room's estimate in its place, `sky` of the title's texel
//! kept under it; unset without host structures standing in: `0.75,0`, the sky kept not at all.
//! Without host structures standing in the diffuse raise also holds the room's slow mean for
//! `0.45` of its light (the mean falling at a quarter of its rising rate), floors dark scenes at
//! `min(0.15, max(0.01, room * 0.25))` tinted by the room's chroma — the global mean's, shaded by
//! the depth shade `open` where a depth view is resolved ([`resolve_depth_view`]; with the
//! stencil plane, as the passes still read it, `open` is `1`) — and caps what the title's probes
//! left, colour for colour, at `min(most, 1.5)` of the estimate. A `CS_RayMiss` program of its own is not followed here: the
//! dispatch that would run a pass for it is outside this module, so the miss replacement is made
//! in the reflections' pass instead, on the texels its cap already rejects.
//! `PENGVIN_AMBIENT_DUMP=<folder>`: a role's buffer is copied out at most every eight seconds, as
//! the title left it and as the passes left it, in files `ambient-<n>-<role>[-After]-<width>x<height>x
//! <depth>.f32` (three floats a texel) or `.u32` (a packed word a texel).

mod passes;
mod spv;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use crate::d3d12x::backend;
use crate::d3d12x::objects::{self, Bound};
use crate::d3d12x::shipped;
use passes::{gather, grab, green, guard, keep, mean, place, raise, volume};

/// Cells across, cells down, and at [`CELLS`] the slow mean of them all: the light around.
const CX: u32 = 64;
const CY: u32 = 36;
const CELLS: u32 = CX * CY;
const CELL_BYTES: usize = 4 << 20;
pub(crate) const CELLS_AT: usize = (1 << 37) - (128 << 20);
/// The points of the estimate of the diffuse light, in the cells' memory after them: 160 x 90, three
/// float4s a point.
const PX: u32 = 160;
const PY: u32 = 90;
pub(crate) const POINTS_AT: usize = CELLS_AT + (2 << 20);
/// Where a buffer is copied out: 48 MiB, three floats a texel of 1920 x 1080 and more. The second
/// half holds the copy made after the passes.
pub(crate) const GRAB_AT: usize = CELLS_AT + CELL_BYTES;
/// S4 depth probe readback: 16 float4 slots right after the cells entries
/// (CELLS + 1 entries), inside the CELL_BYTES reservation and before
/// POINTS_AT. Aborted at start() if it ever stops fitting there.
pub(crate) const PROBE_AT: usize = CELLS_AT + (CELLS as usize + 1) * 16;
pub(crate) const PROBE_BYTES: usize = 256;
const _: () = assert!(CELLS_AT + (CELLS as usize + 1) * 16 + 256 <= POINTS_AT);
/// Run18b probe ring (env-gated): after GRAB block (48MiB), 4MiB, no overlap.
pub(crate) const R18B_RING_AT: usize = CELLS_AT + CELL_BYTES + (48 << 20);
pub(crate) const R18B_RING_BYTES: usize = 4 << 20;
pub(crate) const GRAB_HALF: usize = 24 << 20;
const GRAB_BYTES: usize = 2 * GRAB_HALF;
/// The share of the way the slow mean takes to the frame's (the reference's default: 25 frames).
pub(crate) const FOLLOW: f32 = 0.04;
const DUMP_EVERY: Duration = Duration::from_secs(8);
/// After a copy was recorded, this long passes before the card is waited for and the copy read.
const DUMP_SETTLE: Duration = Duration::from_millis(250);

/// A program of the title the passes follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Role {
    /// Keeps the light the visible surfaces send out.
    Radiance,
    /// Keeps the reflections of the frames before.
    Reflect,
    /// Adds the lamps' light to what the air scatters.
    Air,
    /// Filters the light of transparent surfaces and particles.
    Alpha,
    /// Resolves the diffuse light of the screen probes.
    Resolve,
}

/// How many roles there are.
pub(crate) const COUNT: usize = 5;

/// Where the resolve reads the scene's depth ([`Role::Resolve`]'s other table): root parameter
/// and place in it, in dwords, as Leonida measured it (`DEPTH`).
pub(crate) const DEPTH: (u8, u32) = (0, 464);

/// Where the fork read the depth of the resolve its prison scene runs
/// (`CS_ScreenProbes_TemporalResolve_ReflectiveCaustics`): that program reads the second channel
/// of the view at [`DEPTH`], the stencil plane, and tests the view here against 0 for the sky.
/// Leonida's `TRUE_DEPTH`.
pub(crate) const TRUE_DEPTH: (u8, u32) = (0, 688);

impl Role {
    /// The root parameter of the program's descriptor table, and the buffer's place in it, in dwords,
    /// where the reference measured them.
    pub(crate) fn at(self) -> (usize, u32) {
        match self {
            Role::Radiance => (1, 16),
            Role::Alpha => (1, 24),
            Role::Air => (1, 32),
            Role::Reflect => (1, 40),
            Role::Resolve => (1, 176),
        }
    }

    /// Whether the role's buffer is a volume of three dimensions (else an image of two).
    pub(crate) fn volume(self) -> bool {
        self == Role::Air || self == Role::Alpha
    }

    /// Whether the role's buffer keeps its light as packed 32-bit words (R9G9B9E5), as the title
    /// keeps the reflections and the diffuse light.
    pub(crate) fn packed(self) -> bool {
        self == Role::Reflect || self == Role::Resolve
    }

    /// The threads a side of a group of the role's pass.
    fn side(self) -> u32 {
        if self.volume() { 4 } else { 8 }
    }

    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// The reference's face programs by the hash of their source, as a pipeline of the title's is made
/// with it (`name_face_programs`, run 14): the face network's operations (matrix products and
/// reductions) and the two programs that rebuild a face's normals from its blend shapes. They use
/// shared memory past the size their header gives, so held to it ([`crate::d3d12x::pipeline`],
/// `options_for_stage`) their results are zeros: in the reference a cutscene's face drew only its
/// eyes and teeth. With `PENGVIN_FACE_LDS` set, theirs is left unbounded, as the reference's are.
const FACE_SOURCES: [&str; 25] = [
    "06f6413e4a4fc36742a4b37036177a0b", "c2aecd5a3f544e3474d689e30caeaeb1", "e3f2eef2226d49f2d6e3ea9d8a632000",
    "342b0d87cf95c4345ca7aa21827ba73a", "e09589d67725763f7606f63d24946090", "1abfe078c28bf8af0ffbab598d06402f",
    "7c8fd37f6a4f6c1b8194db7ff54d0f57", "b003d4e95a37df616f0b3357f93ddebb", "a13c8176c618675cfc08dbb53d80cf55",
    "ac791f92ac57d2c98f3daf138a9e1abc", "cd787dc0ed34755346f089b895693648", "7df1b41bdd0e16bdd0e5f5904a912aad",
    "3244fa8c958c832151b6ee4aedb5b8ac", "c21e112a2b8331266a6a9ad353b09853", "c7bf4447afa4ec06fd2d64e3c8cb01bd",
    "b233b514392e7522091f49c464217d93", "cdc6cf5898a331c7f700e708c0717d58", "6e8f35ae3f5b41777624845676707352",
    "162589577f766c88198a51392b5dbff5", "f901aef89548b45c03a9833eb1ef9964", "bc99d464bdd2c81f410163ea8c40f948",
    "7ad7eb4ef78abcdcab37e24ba8b5cb69", "c0ddde9a63b2ce3164f5b472272f2459", "85a0d61a4f2b58e43c34895c91785ae8",
    "c18c1a4262166eaa8024aa5c1c363781",
];

fn face_lds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PENGVIN_FACE_LDS").is_some())
}

/// Whether the v2 stand-in runs (`PENGVIN_AMBIENT_V2`): unset, or any value but `0` once trimmed,
/// is on; `0` is off, and every v2 path below then emits and parses exactly as the legacy one did.
fn v2() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("PENGVIN_AMBIENT_V2").map_or(true, |v| v.trim() != "0"))
}

/// Whether the host's structures stand in for the title's rays, as the reference's `rt::on()`:
/// `crate::host_rt::active()`, which answers without asking the host (false until it was probed,
/// the reading the barriers take). `probe()` is not called here: it would settle the builder
/// decision, and open the device, from ambient init.
fn host_rt_on() -> bool {
    crate::host_rt::active()
}

/// Whether the resolve's depth is looked for at [`TRUE_DEPTH`] first
/// (`PENGVIN_AMBIENT_TRUE_DEPTH=1`; off by default: [`DEPTH`] alone, as Leonida's
/// `LEONIDA_AMBIENT_TRUE_DEPTH` is). With it, a resolve whose view there is a depth plane of the
/// image's size gives the passes that one; any other keeps [`DEPTH`].
pub(crate) fn true_depth() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PENGVIN_AMBIENT_TRUE_DEPTH").is_some_and(|v| v == "1"))
}

/// Strength and radius (in metres) of the creases' shade (`PENGVIN_AMBIENT_SHADE=<strength>,
/// <radius>`; Leonida's `shade()`, default `1.0, 0.6`). Non-finite fields keep the default.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| parse_shade(&std::env::var("PENGVIN_AMBIENT_SHADE").unwrap_or_default()))
}

/// [`shade`] from its setting: each field the default unless it parses finite.
fn parse_shade(raw: &str) -> [f32; 2] {
    let mut shade = [1.0, 0.6];
    for (to, v) in shade.iter_mut().zip(raw.split(',')) {
        if let Some(v) = v.trim().parse::<f32>().ok().filter(|v| v.is_finite()) {
            *to = v;
        }
    }
    shade
}

/// Whether a view record is a depth plane the passes may read depth from, in Leonida's rule as
/// far as Pengvin's records carry it: a depth format (`dxgi_is_depth`) of the image's size, and
/// not one of the stencil-typeless formats (`DXGI_FORMAT_X32_TYPELESS_G8X24_UINT` /
/// `X24_TYPELESS_G8_UINT`, 118/119) whose plane 0 is the stencil — Leonida's `is_depth_srv`
/// exclusions. Leonida also requires a Texture2D SRV with `PlaneSlice` (word 6) 0; Pengvin's
/// record words carry no plane or dimension, so size and format are what is tested here.
pub(crate) fn depth_view_ok(dxgi: u32, width: u32, height: u32, image_w: u32, image_h: u32) -> bool {
    (width, height) == (image_w, image_h)
        && backend::dxgi_is_depth(dxgi)
        && !matches!(dxgi, 118 | 119)
}

/// The depth view resolved for the passes: a real depth plane, or the stencil plane (no depth
/// read, every point far away). Recorded by [`resolve_depth_view`] for [`depth_on`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum DepthView {
    Stencil,
    Real(View, [u32; 8]),
}

static DEPTH_VIEW: RwLock<Option<DepthView>> = RwLock::new(None);

/// Whether a real depth view was resolved: the depth passes (normal, crease shade, depth-first
/// weights) run only then; otherwise they emit exactly as they always have.
/// Whether the depth passes may read depth: on unless
/// PENGVIN_AMBIENT_DEPTH=0 (default on, S4). Off keeps the stencil
/// fallback exactly as before.
pub(crate) fn ambient_depth_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("PENGVIN_AMBIENT_DEPTH").map_or(true, |v| v.trim() != "0"))
}

pub(crate) fn depth_on() -> bool {
    ambient_depth_enabled()
        && read(&DEPTH_VIEW).as_ref().is_some_and(|view| matches!(view, DepthView::Real(_, _)))
}

/// Whether this record names a depth plane of the image's size (see [`depth_view_ok`]).
pub(crate) fn depth_fits(words: &[u32; 8], image_w: u32, image_h: u32) -> Option<View> {
    parse_record_raw(words)
        .filter(|(view, code)| *code != 13 && depth_view_ok(view.dxgi, view.width, view.height, image_w, image_h))
        .map(|(view, _)| view)
}

/// The depth plane beside a stencil plane (Leonida's companion search, adapted to
/// console records): a candidate record of the SAME texture (same base address)
/// whose format is the depth pairing of the stencil record's typeless format
/// (118 -> 47, 119 -> 46) and that fits the image. Returns the candidate's
/// record words and its view.
pub(crate) fn companion_depth(
    stencil_words: &[u32; 8],
    candidates: impl IntoIterator<Item = [u32; 8]>,
    image_w: u32,
    image_h: u32,
) -> Option<([u32; 8], View)> {
    let (stencil, _) = parse_record_raw(stencil_words)?;
    let expected = match stencil.dxgi {
        118 => 47,
        119 => 46,
        _ => return None,
    };
    candidates.into_iter().find_map(|words| {
        let (view, code) = parse_record_raw(&words)?;
        // AMD code 13 records are not depth samples, whatever format the
        // inverse mapping aliases them to.
        if code == 13 {
            return None;
        }
        // Same allocation, not same base address: console depth/stencil SRV
        // records point at planes inside one allocation, so compare the
        // tracked allocation bases. Exact VA equality is the fallback when
        // the address is the allocation base itself (and in unit tests,
        // where no allocation is tracked).
        let same_allocation = view.va != 0
            && (view.va == stencil.va
                || matches!(
                    (
                        crate::d3d12x::textures::tracked_spanning(view.va),
                        crate::d3d12x::textures::tracked_spanning(stencil.va),
                    ),
                    (Some((a, _)), Some((b, _))) if a == b
                ));
        (same_allocation
            && view.dxgi == expected
            && depth_view_ok(view.dxgi, view.width, view.height, image_w, image_h))
            .then_some((words, view))
    })
}

/// Resolve the depth view for the passes from the records at [`DEPTH`] (and, with
/// [`true_depth`], at [`TRUE_DEPTH`] first), as Leonida's caller does: a depth plane of the
/// image's size ([`depth_view_ok`]) is `Real`; the stencil plane — or anything else — is
/// `Stencil`, said once, and no depth is read. The companion depth plane of the same texture
/// (Leonida's search over the program's other SRVs) is not made here: it needs the program's
/// bindings, which only the list side holds. Recorded for [`depth_on`]; the list side calls
/// this with the words it reads at those places, and binds the view it returns.
#[allow(dead_code)] // called by the list-side depth binding (see the module doc); not yet wired
pub(crate) fn resolve_depth_view(
    depth_words: &[u32; 8],
    true_words: Option<&[u32; 8]>,
    image_w: u32,
    image_h: u32,
) -> DepthView {
    let fits = |words: &[u32; 8]| depth_fits(words, image_w, image_h).map(|view| (view, *words));
    let from_true = true_depth().then(|| true_words.and_then(fits)).flatten();
    let resolved = if let Some((view, words)) = from_true {
        static SAID: OnceLock<()> = OnceLock::new();
        SAID.get_or_init(|| {
            tracing::info!("AMBIENT: the stand-in reads depth at table offset 688 (PENGVIN_AMBIENT_TRUE_DEPTH=1)");
        });
        DepthView::Real(view, words)
    } else if let Some((view, words)) = fits(depth_words) {
        DepthView::Real(view, words)
    } else {
        static SAID: OnceLock<()> = OnceLock::new();
        SAID.get_or_init(|| {
            tracing::warn!(
                "AMBIENT: the resolve's view at the depth's place is the stencil plane (or no depth plane of the image's size): no depth is read, every point stays far away"
            );
        });
        DepthView::Stencil
    };
    *lock(&DEPTH_VIEW) = Some(resolved);
    resolved
}

thread_local! {
    /// The pipeline being made on this thread is one of theirs.
    static FACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the pipeline made from the shader of this source hash is to have its shared memory left
/// unbounded; said so until [`built`].
pub(crate) fn face(hash: Option<[u8; 16]>) -> bool {
    let found = face_lds() && hash.is_some_and(|hash| {
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        FACE_SOURCES.iter().any(|face| hex == *face)
    });
    FACE.with(|face| face.set(found));
    found
}

/// The pipeline is made: the next one is not one of theirs.
pub(crate) fn built() {
    FACE.with(|face| face.set(false));
}

/// Whether the pipeline being made is one of the face programs's.
pub(crate) fn face_now() -> bool {
    FACE.with(std::cell::Cell::get)
}

/// A role by its program's name in the container.
fn role_of_name(name: &str) -> Option<Role> {
    let has = |part: &str| name.contains(part);
    if has("CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has("CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if has("CS_UpdateHistory") {
        Some(Role::Reflect)
    } else if has("CS_SpatialFilterAlpha") {
        Some(Role::Alpha)
    } else if has("CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else {
        None
    }
}

/// The names looked for in the title's shader containers.
const WANTS: [&str; COUNT] = [
    "CS_CacheScreenSpaceRadiance",
    "CS_UpdateHistory",
    "CS_AccumulateLocalLightInscatteringVolume",
    "CS_SpatialFilterAlpha",
    "CS_ScreenProbes_TemporalResolve",
];

struct Set {
    reflect: f32,
    air: f32,
    alpha: f32,
    /// The share of the estimate the diffuse light is raised to (the reference's `LEONIDA_AMBIENT`).
    /// Below zero: the light is only bounded by the estimate, never raised to it (its size is the
    /// level): for a host where the title's own rays find something, and its own light is right
    /// where it is the lower.
    light: f32,
    /// The most the title's own diffuse light may keep of the estimate's light (`LEONIDA_AMBIENT_MOST`).
    most: f32,
    /// The specular stand-in (`PENGVIN_AMBIENT_SPECULAR=<share>[,<sky>]`, the reference's
    /// specular setting: `share` of the room estimate in place of an over-cap reflection texel,
    /// `sky` of the title's texel kept under it): `share` 0 is off. Only ever set with the v2
    /// stand-in on; with it off both are 0 and the reflections' pass is the legacy one.
    spec_share: f32,
    spec_sky: f32,
    dump: Option<PathBuf>,
}

impl Set {
    fn cap(&self, role: Role) -> f32 {
        match role {
            Role::Reflect => self.reflect,
            Role::Air => self.air,
            Role::Alpha => self.alpha,
            Role::Radiance | Role::Resolve => 0.0,
        }
    }
}

/// One field of the csv: parses finite, else `None` (the field is there, or not).
fn csv_part(parts: &[&str], i: usize) -> Option<f32> {
    parts.get(i).and_then(|part| part.parse::<f32>().ok()).filter(|v| v.is_finite())
}

/// [`parse_specular`] of `PENGVIN_AMBIENT_SPECULAR` when only the v2 stand-in asks: the value
/// given, else the reference's automatic `0.75,0` without host structures standing in (the
/// stable, depth-free fill; `=0` or an unparsable share turns it off), else off.
fn specular_setting() -> (f32, f32) {
    match std::env::var("PENGVIN_AMBIENT_SPECULAR") {
        Ok(val) => parse_specular(&val),
        Err(_) if !host_rt_on() => {
            tracing::info!(
                "AMBIENT: specular fallback enabled automatically at 0.75,0.0 (set PENGVIN_AMBIENT_SPECULAR=0 to disable)"
            );
            (0.75, 0.0)
        }
        Err(_) => (0.0, 0.0),
    }
}

/// `<share>[,<sky>]`: a finite share over 0, and `sky` clamped to `0..=1` (0 when missing or
/// unparsable); anything else is off, as the reference's `parse_specular` is.
fn parse_specular(set: &str) -> (f32, f32) {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let Some(share) = parts.next().flatten().filter(|v| *v > 0.0) else {
        return (0.0, 0.0);
    };
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    (share, sky)
}

fn set() -> Option<Arc<Set>> {
    static SET: OnceLock<Option<Arc<Set>>> = OnceLock::new();
    SET.get_or_init(|| {
        let raw = std::env::var("PENGVIN_AMBIENT").ok()?;
        let raw = raw.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("off") {
            return None;
        }
        let parts: Vec<&str> = raw.split([',', ' ']).map(str::trim).filter(|part| !part.is_empty()).collect();
        let at = |i: usize, fallback: f32| csv_part(&parts, i).unwrap_or(fallback);
        let v2_on = v2();
        // The reference's `air()`/`alpha()` defaults, for a field the csv omits: without host
        // structures standing in the air is bounded at `1.0` of the light around and the alpha
        // volume at `0.5` (with them: the air left alone, the alpha at `1`). A field given is
        // the user's (`0` included); one that does not parse is `0`, never the default. With
        // the v2 stand-in off, an omitted or unparsable field is the legacy fallback.
        let air = if v2_on {
            match csv_part(&parts, 1) {
                Some(v) => v,
                None if parts.get(1).is_some() => 0.0,
                None => if host_rt_on() { 0.0 } else { 1.0 },
            }
        } else {
            at(1, 1.5)
        };
        let alpha = if v2_on {
            match csv_part(&parts, 2) {
                Some(v) => v,
                None if parts.get(2).is_some() => 0.0,
                None => if host_rt_on() { 1.0 } else { 0.5 },
            }
        } else {
            at(2, 4.0)
        };
        let (spec_share, spec_sky) = if v2_on { specular_setting() } else { (0.0, 0.0) };
        let set = Set {
            reflect: at(0, 0.5),
            air,
            alpha,
            light: at(3, 0.8),
            most: at(4, 4.0),
            spec_share,
            spec_sky,
            dump: std::env::var_os("PENGVIN_AMBIENT_DUMP").map(Into::into),
        };
        (set.reflect > 0.0 || set.air > 0.0 || set.alpha > 0.0 || set.light != 0.0).then(|| Arc::new(set))
    })
    .clone()
}

static BROKEN: AtomicBool = AtomicBool::new(false);
/// Whether the light around was measured once: the estimate of the diffuse light has something to
/// begin with.
static KEPT: AtomicBool = AtomicBool::new(false);

/// The role's cap, as a multiple of the light around.
pub(crate) fn cap(role: Role) -> f32 {
    set().map_or(0.0, |set| set.cap(role))
}

/// The share of the estimate the diffuse light is raised to, and the most the title's own light may
/// keep of it.
pub(crate) fn light() -> (f32, f32) {
    set().map_or((0.0, 0.0), |set| (set.light.abs(), set.most))
}

/// The diffuse light is only bounded, never raised to the estimate.
pub(crate) fn bound_only() -> bool {
    set().is_some_and(|set| set.light < 0.0)
}

/// The light around was measured: from now on the diffuse light is raised.
pub(crate) fn kept_now() {
    KEPT.store(true, Ordering::Relaxed);
}

/// Whether the diffuse light is raised: asked for, and the light around measured once.
pub(crate) fn raising() -> bool {
    // S4: a resolved depth view also lifts the light=0 seat disable, so the
    // depth binding and the raise run under the harness seat settings too.
    (light().0 > 0.0 || depth_on()) && KEPT.load(Ordering::Relaxed)
}

/// Whether the buffers are copied out as the title left them.
pub(crate) fn dumping() -> bool {
    set().is_some_and(|set| set.dump.is_some())
}

/// Diagnostic probe (Run 3): overwrite `CS_CacheScreenSpaceRadiance` with constant `(0, 2, 0)`.
pub(crate) fn green_radiance() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("PENGVIN_AMBIENT_GREEN_RADIANCE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on" | "yes"))
    })
}

/// Diagnostic probe (Run 4): dump consecutive Resolve frames F0/F1 + history VA/CBVs + Resolve Srv inputs.
pub(crate) fn resolve_probe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("PENGVIN_AMBIENT_RESOLVE_PROBE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on" | "yes"))
    })
}

pub(crate) fn parse_record_raw(words: &[u32; 8]) -> Option<(View, u32)> {
    let (va, code, width, height, depth) = of_record(words)?;
    Some((View { va, width, height, depth, dxgi: dxgi_of(code) }, code))
}

/// The passes are on: asked for, and their memory could be made.
pub(crate) fn on() -> bool {
    set().is_some() && !BROKEN.load(Ordering::Relaxed)
}

fn lock<T>(held: &RwLock<Option<T>>) -> RwLockWriteGuard<'_, Option<T>> {
    held.write().unwrap_or_else(|e| e.into_inner())
}

fn read<T>(held: &RwLock<Option<T>>) -> RwLockReadGuard<'_, Option<T>> {
    held.read().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ProbeStage {
    Evaluate = 0,
    Inject = 1,
    Prefilter = 2,
    SpatialFilter = 3,
    Upscale = 4,
    Apply = 5,
}

impl ProbeStage {
    pub(crate) fn name(self) -> &'static str {
        match self {
            ProbeStage::Evaluate => "Evaluate",
            ProbeStage::Inject => "Inject",
            ProbeStage::Prefilter => "Prefilter",
            ProbeStage::SpatialFilter => "SpatialFilter",
            ProbeStage::Upscale => "Upscale",
            ProbeStage::Apply => "Apply",
        }
    }

    pub(crate) fn slots(self) -> &'static [u32] {
        match self {
            ProbeStage::Evaluate => &[64, 72, 40, 48, 56],
            ProbeStage::Inject => &[104, 112, 120, 640, 712, 744],
            ProbeStage::Prefilter => &[24, 32, 40, 48, 56, 64],
            ProbeStage::SpatialFilter => &[104, 112, 48, 56, 64, 72],
            ProbeStage::Upscale => &[80, 88, 96, 48, 56, 64, 72],
            ProbeStage::Apply => &[24, 32, 688, 752],
        }
    }
}

fn probe_stage_of_name(name: &str) -> Option<ProbeStage> {
    if name.contains("CS_ScreenProbes_EvaluateRayRequests") {
        Some(ProbeStage::Evaluate)
    } else if name.contains("CS_ScreenProbes_Inject") {
        Some(ProbeStage::Inject)
    } else if name.contains("CS_ScreenProbes_PrefilterRadianceMips") {
        Some(ProbeStage::Prefilter)
    } else if name.contains("CS_ScreenProbes_RadianceSpatialFilter") {
        Some(ProbeStage::SpatialFilter)
    } else if name.contains("CS_SpatialFilter") {
        Some(ProbeStage::SpatialFilter)
    } else if name.contains("CS_ScreenProbes_Upscale_") && !name.contains("PerProbeData") {
        Some(ProbeStage::Upscale)
    } else if name.contains("CS_ApplyProbeIrradiance") {
        Some(ProbeStage::Apply)
    } else {
        None
    }
}

const PROBE_WANTS: [&str; 7] = [
    "CS_ScreenProbes_EvaluateRayRequests",
    "CS_ScreenProbes_Inject",
    "CS_ScreenProbes_PrefilterRadianceMips",
    "CS_ScreenProbes_RadianceSpatialFilter",
    "CS_SpatialFilter",
    "CS_ScreenProbes_Upscale_",
    "CS_ApplyProbeIrradiance",
];

static ROLES: RwLock<Option<HashMap<u32, Role>>> = RwLock::new(None);
static PROBE_STAGES: RwLock<Option<HashMap<u32, ProbeStage>>> = RwLock::new(None);
static NAMES: RwLock<Option<HashMap<[u8; 16], String>>> = RwLock::new(None);
static WAITING: RwLock<Option<Vec<(u32, [u8; 16])>>> = RwLock::new(Some(Vec::new()));

pub(crate) fn probe_stage_of(program: u32) -> Option<ProbeStage> {
    read(&PROBE_STAGES).as_ref()?.get(&program).copied()
}

/// The role of the compute program of this id, if it keeps a light buffer and its name is known.
pub(crate) fn role_of(program: u32) -> Option<Role> {
    read(&ROLES).as_ref()?.get(&program).copied()
}

/// A compute pipeline of the title's database is made. Its program is named by the hash of its
/// shader's container, which the thread of [`start`] reads; until then the pair waits.
pub(crate) fn named(program: u32, hash: Option<[u8; 16]>) {
    let Some(hash) = hash else { return };
    if !on() {
        return;
    }
    if let Some(name) = read(&NAMES).as_ref().and_then(|names| names.get(&hash)).cloned() {
        if let Some(role) = role_of_name(&name) {
            static SAID: [std::sync::Once; COUNT] = [const { std::sync::Once::new() }; COUNT];
            SAID[role.index()].call_once(|| {
                tracing::info!(?role, program = format!("{program:08x}"), "AMBIENT: a program that keeps a light buffer is known by its source");
            });
            note_role(program, role);
        }
        if resolve_probe()
            && let Some(stage) = probe_stage_of_name(&name)
        {
            lock(&PROBE_STAGES).get_or_insert_with(Default::default).insert(program, stage);
        }
        return;
    }
    if let Some(waiting) = lock(&WAITING).as_mut() {
        waiting.push((program, hash));
    } else {
        static DROPPED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if DROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 100000 {
            tracing::info!(
                program = format!("{program:08x}"),
                hash = hash.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                "AMBIENT: a compute program created before start() is dropped by named()"
            );
        }
    }
}

fn note_role(program: u32, role: Role) {
    lock(&ROLES).get_or_insert_with(Default::default).insert(program, role);
}

/// Makes the passes' memory and starts the thread that finds the programs they follow.
pub(crate) fn start() {
    let Some(set) = set() else { return };
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let made =
            crate::um::own_at(CELLS_AT, CELL_BYTES).is_some() && crate::um::own_at(GRAB_AT, GRAB_BYTES).is_some();
            // Diagnostic (run83_r18b): probe ring alloc (env-gated).
            if std::env::var_os("PENGVIN_R18B_PROBE").is_some_and(|v| !v.is_empty() && v != "0") {
                let _ = crate::um::own_at(R18B_RING_AT, R18B_RING_BYTES);
                unsafe { std::ptr::write_bytes(R18B_RING_AT as *mut u8, 0, R18B_RING_BYTES) };
            }
        if !made {
            tracing::error!("AMBIENT: the memory of the light cells could not be made: the light buffers are not bounded");
            BROKEN.store(true, Ordering::Relaxed);
            return;
        }
        unsafe { std::ptr::write_bytes(CELLS_AT as *mut u8, 0, CELL_BYTES) };
        // S4 depth probe slots: NaN sentinel so unwritten slots read back as
        // such. Aborted here (warned) if the slots stop fitting before POINTS_AT.
        if PROBE_AT + PROBE_BYTES <= POINTS_AT {
            for i in 0..(PROBE_BYTES / 4) {
                unsafe { (PROBE_AT as *mut u32).add(i).write(0x7fc0_0000); }
            }
        } else {
            tracing::warn!("AMBIENT: depth probe readback does not fit before POINTS_AT; probe disabled");
        }
        lock(&WAITING).get_or_insert_with(Default::default);
        tracing::info!(
            reflect = set.reflect,
            air = set.air,
            alpha = set.alpha,
            light = set.light,
            most = set.most,
            spec_share = set.spec_share,
            spec_sky = set.spec_sky,
            v2 = v2(),
            "AMBIENT: the light buffers are bounded after the title's programs"
        );
        if std::thread::Builder::new().name("ambient-scan".into()).spawn(scan).is_err() {
            tracing::warn!("AMBIENT: the thread that reads the shader containers could not start: no dispatch is followed");
            finish_scan(HashMap::new(), HashMap::new(), HashMap::new());
        }
    });
}

/// Reads the containers the roles' programs are named by, and their programs' ids.
fn scan() {
    let started = Instant::now();
    let mut names = HashMap::new();
    let mut roles = HashMap::<u32, Role>::new();
    let mut stages = HashMap::<u32, ProbeStage>::new();
    let mut found = Vec::new();
    let mut wants: Vec<&str> = WANTS.to_vec();
    if resolve_probe() {
        wants.extend_from_slice(&PROBE_WANTS);
    }
    let read = pengvin_core::paths::configured("game").map_or(Err("no game in config.toml".to_owned()), |game| {
        shipped::visit_named_containers_matching(&game, &wants, |name, container| {
            let Ok(container) = container else { return };
            if let Some(hash) = container
                .part(pengvin_shader::FourCC(*b"HASH"))
                .and_then(|part| part.data.get(4..20))
                .and_then(|hash| <[u8; 16]>::try_from(hash).ok())
            {
                names.entry(hash).or_insert_with(|| name.to_owned());
            }
            let role = role_of_name(name);
            let stage = if resolve_probe() { probe_stage_of_name(name) } else { None };
            if role.is_none() && stage.is_none() {
                return;
            }
            let Some(part) = pengvin_shader::selected_native_part(&container) else { return };
            let Ok(programs) = pengvin_shader::native_programs(part.data) else { return };
            for program in &programs {
                if program.stage == pengvin_shader::HwStage::Cs {
                    let id = pengvin_shader::spirv::program_id(&program.code);
                    if let Some(r) = role {
                        roles.insert(id, r);
                        found.push((r, id, program.code.len()));
                    }
                    if let Some(s) = stage {
                        stages.insert(id, s);
                    }
                }
            }
        })
    });
    found.sort_by_key(|(role, id, _)| (role.index(), *id));
    found.dedup();
    for (role, program, len) in found {
        tracing::info!(?role, program = format!("{program:08x}"), len, "AMBIENT: a program that keeps a light buffer is known by its code");
    }
    if resolve_probe() {
        // Production compute pipelines are built from fspx slices of the
        // shipped DB entries, whose program ids differ from the native
        // slices registered above; Upscale/Apply dispatches therefore
        // miss probe_stage_of and never capture. Register every slice
        // variant's id for stage containers (by source hash) as well.
        if let Some(game) = pengvin_core::paths::configured("game") {
            if let Ok(db) = shipped::Shipped::open(&game) {
                for k in 0..db.compute_count() {
                    let Ok(c) = db.compute(k) else { continue };
                    let Some(hash) = shipped::source_hash(c.meta) else { continue };
                    let Some(name) = names.get(&hash) else { continue };
                    let Some(stage) = probe_stage_of_name(name) else { continue };
                    for flags in [None, Some(0x0100_0000u32), Some(0x400), Some(0x800), Some(0xc00)] {
                        if let Ok(cs) = pengvin_shader::fspx_compute_slices(c.packet, c.hash, c.code, c.meta, flags) {
                            stages.insert(pengvin_shader::spirv::program_id(&cs.code), stage);
                        }
                    }
                }
            }
        }
    }
    match read {
        Ok(()) => tracing::info!(
            programs = roles.len(),
            ms = started.elapsed().as_millis() as u64,
            "AMBIENT: the programs that keep light buffers are known"
        ),
        Err(why) => {
            tracing::warn!(%why, "AMBIENT: the shader containers could not be read: no dispatch is followed")
        }
    }
    finish_scan(names, roles, stages);
    name_face_programs();
}

/// The reference's face programs (`shader_cache.rs` of Leonida_v540), by the first 16 hex of BLAKE3
/// of their containers: there their shared memory is left unbounded, for held to the size their
/// header gives, their results are zeros and a cutscene's face draws only its eyes and teeth.
const FACE_PROGRAMS: [&str; 25] = [
    "38a65783327c30b6", "60c4f9d76c3aed89", "3eed5349508763fb", "25c0eac2493ca478",
    "f8425d3c03df62a0", "44679bc29abcf17a", "d603b4c3b6505026", "3931481a3e2ff49f",
    "7031554d409c394f", "e72489e94f2e167a", "e52a6557e730c889", "c41ee78453b1eed8",
    "fcbb2e25040a325b", "24a83bd1f400880f", "6b1ec09dad51d662", "95efe597345a9e17",
    "e45172602f6280b6", "0709e8356abd9082", "e4576c6eca0f8ce3", "6831220e1ed5878f",
    "433e7b2c5496ceea", "7de0f9db96ddd295", "3d65925d7cd4a39a", "7ae4af7c4309b836",
    "e4a7e088c7780ce8",
];

/// With `PENGVIN_FACE_NAMES=<file>`: every container of the title's is digested as the reference
/// digests its shaders, and the face programs' are written there by name, with what this runtime
/// knows them by (the hash of their source, their programs' ids).
fn name_face_programs() {
    let Some(file) = std::env::var_os("PENGVIN_FACE_NAMES").map(PathBuf::from) else { return };
    let started = Instant::now();
    let mut rows = Vec::new();
    let mut seen = 0;
    let read = pengvin_core::paths::configured("game").map_or(Err("no game in config.toml".to_owned()), |game| {
        shipped::visit_containers_as_bytes(&game, "", None, &mut |name, bytes| {
            seen += 1;
            let digest = blake3::hash(bytes).to_hex();
            let Some(face) = FACE_PROGRAMS.iter().find(|face| digest.starts_with(*face)) else { return };
            let Ok(container) = pengvin_shader::Container::parse(bytes) else { return };
            let source = container
                .part(pengvin_shader::FourCC(*b"HASH"))
                .and_then(|part| part.data.get(4..20))
                .map(|hash| hash.iter().map(|b| format!("{b:02x}")).collect::<String>())
                .unwrap_or_default();
            let programs = pengvin_shader::selected_native_part(&container)
                .and_then(|part| pengvin_shader::native_programs(part.data).ok())
                .unwrap_or_default()
                .iter()
                .map(|program| format!("{:?}:{:08x}", program.stage, pengvin_shader::spirv::program_id(&program.code)))
                .collect::<Vec<_>>()
                .join(" ");
            rows.push(format!("{face}\t{name}\t{source}\t{programs}"));
        }, |_, _| ())
    });
    match read {
        Ok(()) => tracing::info!(
            containers = seen,
            faces = rows.len(),
            ms = started.elapsed().as_millis() as u64,
            "AMBIENT: the containers are digested as the reference digests its shaders"
        ),
        Err(why) => tracing::warn!(%why, "AMBIENT: the containers could not be digested"),
    }
    let _ = std::fs::write(&file, rows.join("\n") + "\n");
}

fn finish_scan(
    names: HashMap<[u8; 16], String>,
    roles: HashMap<u32, Role>,
    mut stages: HashMap<u32, ProbeStage>,
) {
    let waiting = lock(&WAITING).take().unwrap_or_default();
    let mut roles = roles;
    for (program, hash) in waiting {
        if let Some(name) = names.get(&hash) {
            if let Some(role) = role_of_name(name) {
                roles.insert(program, role);
            }
            if resolve_probe()
                && let Some(stage) = probe_stage_of_name(name)
            {
                stages.insert(program, stage);
            }
        }
    }
    *lock(&NAMES) = Some(names);
    lock(&ROLES).get_or_insert_with(Default::default).extend(roles);
    if resolve_probe() {
        lock(&PROBE_STAGES).get_or_insert_with(Default::default).extend(stages);
    }
}

/// A buffer a dispatch may write: the texture behind the record the title binds there.
#[derive(Clone, Copy, Debug)]
pub(crate) struct View {
    /// The address of the texture (what the runtime tracks it by).
    pub va: u64,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The texture's format (DXGI).
    pub dxgi: u32,
}

/// A record of the title's, as the runtime's own encoder writes one (`descriptors::native::
/// encode_offline_image_tsharp`): the texture's address over the first two words, the width's low
/// bits and the format in the second, the width and the height in the third, the depth in the fifth.
/// The size the card takes the texture for, with the address and the format's code.
fn of_record(words: &[u32; 8]) -> Option<(u64, u32, u32, u32, u32)> {
    let width = (((words[2] & 0xFFF) << 2) | (words[1] >> 30)).checked_add(1)?;
    let height = ((words[2] >> 14) & 0x3FFF).checked_add(1)?;
    let depth = (words[4] & 0x1FFF).checked_add(1)?;
    let sane = (1..=16384).contains(&width) && (1..=16384).contains(&height) && (1..=8192).contains(&depth);
    sane.then(|| (u64::from(words[0]) << 8, (words[1] >> 20) & 0x1FF, width, height, depth))
}

/// The format (DXGI) the runtime's record names by `code`.
fn dxgi_of(code: u32) -> u32 {
    // AMD console codes first: 5 is the stencil plane marker (DXGI 118,
    // rejected as depth by depth_view_ok) and 22 is its depth companion
    // (DXGI 47); both alias ambiguously through the Vk-format inverse.
    match code {
        5 => 118,
        22 => 47,
        _ => (1..=130u32).find(|&dxgi| crate::d3d12x::backend::dxgi_to_vk_format(dxgi) & 0x1FF == code).unwrap_or(0),
    }
}

/// The buffer of a role behind a console descriptor of the title's (a T#, as it lies in the heap):
/// the size its record gives the texture. The record itself goes to the card in the passes, as the
/// title's programs give it.
pub(crate) fn tsharp_buffer(words: &[u32; 8], role: Role) -> Option<View> {
    static MISSED: [std::sync::Once; COUNT] = [const { std::sync::Once::new() }; COUNT];
    static REACHED: [std::sync::Once; COUNT] = [const { std::sync::Once::new() }; COUNT];
    let missed = |why: &str| {
        MISSED[role.index()].call_once(|| {
            tracing::warn!(
                ?role,
                words = words.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" "),
                why,
                "AMBIENT: the texture behind one of the title's own descriptors is not reached: it is left as the title keeps it"
            );
        });
    };
    if words.iter().all(|&w| w == 0) {
        missed("the descriptor is empty");
        return None;
    }
    let Some((va, code, width, height, depth)) = of_record(words) else {
        missed("the size its record gives is not a texture's");
        return None;
    };
    let view = View { va, width, height, depth, dxgi: dxgi_of(code) };
    REACHED[role.index()].call_once(|| {
        // What the runtime keeps of the texture by this address, where it does: to compare with the record.
        let known = crate::d3d12x::textures::tracked_spanning(va).map(|(at, res)| {
            format!("{at:#x}: dxgi {} {}x{}x{}", res.format, res.width, res.height, res.depth_or_array_size)
        });
        tracing::info!(
            ?role,
            words = words.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" "),
            va = format!("{va:#x}"),
            code,
            dxgi = view.dxgi,
            width,
            height,
            depth,
            known = known.unwrap_or_default(),
            "AMBIENT: the buffer is the texture behind one of the title's own descriptors"
        );
    });
    Some(view)
}

/// What a pass takes: its push constants.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Args {
    /// The texture's record, as the title's program binds it.
    pub sharp: [u32; 8],
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The cells.
    pub cells: u64,
    /// Where a copy of the buffer goes.
    pub out: u64,
    /// The cap, as a multiple of the light around.
    pub cap: f32,
    /// The share of the way the slow mean takes.
    pub follow: f32,
    /// The share of the estimate the diffuse light is raised to.
    pub level: f32,
    /// The most the title's own diffuse light may keep of the estimate's light.
    pub most: f32,
    /// The points of the estimate.
    pub points: u64,
    /// The resolved depth view's address (0 = stencil fallback / unresolved):
    /// the passes read depth texels from it when `with_depth` was baked in.
    pub depth_at: u64,
    /// The resolved depth view record, raw words (w0..w7 as the title wrote
    /// them): the passes read depth texels through a raw-descriptor load on
    /// this record, never through a raw address.
    pub depth_sharp: [u32; 8],
}

/// The passes. Each is built once for every role it runs for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Pass {
    /// The radiance image to the cells.
    Keep,
    /// The cells' mean.
    Mean,
    /// The reflections bounded.
    Guard,
    /// A volume's light bounded.
    Volume,
    /// Where the cells lie.
    Place,
    /// The cells' light about the points.
    Gather,
    /// The diffuse light raised to the estimate and bounded.
    Raise,
    /// The diffuse light bounded by the estimate only.
    Bound,
    /// Overwrite radiance image with constant `(0, 2, 0)` for feedback probe.
    Green,
    /// The buffer copied out.
    Grab,
}

static PASSES: RwLock<Option<HashMap<(Pass, Role), Arc<Bound>>>> = RwLock::new(None);

/// The pass's stage object as it runs for the role.
pub(crate) fn bound(pass: Pass, role: Role) -> Option<Arc<Bound>> {
    let vk = backend::get()?;
    let key = (pass, role);
    if let Some(found) = read(&PASSES).as_ref().and_then(|passes| passes.get(&key)) {
        return Some(Arc::clone(found));
    }
    let code = words(pass, role);
    // With `PENGVIN_AMBIENT_SPV=<folder>`, the pass's SPIR-V is written there before the card takes it.
    if let Some(folder) = std::env::var_os("PENGVIN_AMBIENT_SPV") {
        let path = std::path::Path::new(&folder).join(format!("{pass:?}-{role:?}.spv"));
        let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
        let _ = std::fs::write(path, bytes);
    }
    let made = objects::internal_compute(vk, &code)
        .inspect_err(|why| tracing::error!(%why, ?pass, ?role, "AMBIENT: a pass's stage object could not be made"))
        .ok()?;
    lock(&PASSES).get_or_insert_with(Default::default).insert(key, Arc::clone(&made));
    Some(made)
}

/// The v2 no-ray switches of the diffuse passes: on with the v2 stand-in, while no host
/// structures stand in. Baked into a pass when it is built ([`bound`] caches by pass and role),
/// so the answer at the first build stands for the process; `host_rt::active()` is settled by
/// the pipelines before a frame's dispatches in practice, and off is the legacy pass verbatim.
fn v2_no_ray() -> bool {
    v2() && !host_rt_on()
}

/// The specular miss replacement as the reflections' pass takes it: the setting's
/// `(share, sky)`, or none when off (the legacy pass).
fn specular_miss() -> Option<(f32, f32)> {
    set().and_then(|set| (set.spec_share > 0.0).then_some((set.spec_share, set.spec_sky)))
}

/// The pass's SPIR-V as it runs for the role.
fn words(pass: Pass, role: Role) -> Vec<u32> {
    // The room's slow mean held for `0.45` of the diffuse light, and the dark-scene floor's
    // cap `0.15` (the reference's no-ray `HOLD`/`FLOOR` defaults); off, the legacy `0.2`/none.
    let no_ray = v2_no_ray();
    let (hold, floor) = if no_ray { (0.45, 0.15) } else { (0.2, 0.0) };
    // The depth passes run only with the v2 stand-in and a resolved real depth view; off (the
    // stencil plane, today always), the raise emits exactly as it always has.
    let with_depth = v2() && depth_on();
    let [strength, radius] = shade();
    match pass {
        Pass::Keep => keep(),
        Pass::Mean => mean(no_ray),
        Pass::Guard => guard(specular_miss()),
        Pass::Volume => volume(),
        Pass::Place => place(with_depth),
        Pass::Gather => gather(with_depth),
        Pass::Raise => raise(false, hold, floor, no_ray, with_depth, strength, radius),
        Pass::Bound => raise(true, hold, floor, no_ray, with_depth, strength, radius),
        Pass::Green => green(),
        Pass::Grab => grab(role.volume(), role.packed()),
    }
}

/// The groups the role's pass runs in over the buffer.
pub(crate) fn groups(role: Role, view: &View) -> [u32; 3] {
    let side = role.side();
    let depth = if role.volume() { view.depth.div_ceil(side) } else { 1 };
    [view.width.div_ceil(side), view.height.div_ceil(side), depth.max(1)]
}

// A copied-out buffer: what it holds, and where it goes.
#[derive(Clone, Copy)]
struct Pending {
    role: Role,
    width: u32,
    height: u32,
    depth: u32,
    packed: bool,
    count: u32,
    at: Instant,
    srv_slot: Option<(&'static str, u32, u64)>,
}

#[derive(Clone, Copy)]
struct PairPending {
    seq: u32,
    width: u32,
    height: u32,
    packed: bool,
    stage: u8, // 1 = F0 grabbed, 2 = F1 grabbed
    at: Instant,
}

static PAIR_PENDING: RwLock<Option<PairPending>> = RwLock::new(None);
static PAIR_NEXT_MS: AtomicU64 = AtomicU64::new(0);
static PAIR_SEQ: AtomicU64 = AtomicU64::new(0);
static SRV_NEXT_MS: AtomicU64 = AtomicU64::new(0);
static SRV_CURSOR: AtomicU64 = AtomicU64::new(0);
static TURN_CURSOR: AtomicU64 = AtomicU64::new(0);
static STAGE_CURSORS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static RADIANCE_GRABBED_ONCE: AtomicBool = AtomicBool::new(false);
static STAGE_LOG_DORM: [AtomicBool; 6] = [const { AtomicBool::new(false) }; 6];
static STAGE_LOG_EARLY: [AtomicBool; 6] = [const { AtomicBool::new(false) }; 6];

pub(crate) fn probe_radiance_once_due() -> bool {
    if read(&PAIR_PENDING).is_some() || read(&PENDING).is_some() {
        return false;
    }
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    if now < 10_000 {
        return false;
    }
    !RADIANCE_GRABBED_ONCE.swap(true, Ordering::Relaxed)
}

pub(crate) fn probe_log_due(stage: ProbeStage) -> Option<&'static str> {
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let idx = stage as usize;
    if now >= 115_000 {
        if !STAGE_LOG_DORM[idx].swap(true, Ordering::Relaxed) {
            return Some("dorm");
        }
    } else if now >= 12_000 && !STAGE_LOG_EARLY[idx].swap(true, Ordering::Relaxed) {
        return Some("early");
    }
    None
}

pub(crate) fn probe_stage_step(stage: ProbeStage) -> Option<usize> {
    if read(&PAIR_PENDING).is_some() || read(&PENDING).is_some() {
        return None;
    }
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let next_srv = SRV_NEXT_MS.load(Ordering::Relaxed);
    if now < 13_500 || now < next_srv {
        return None;
    }
    // 7-way turn rotation: 0..5 = ProbeStage, 6 = Resolve SRVs (focus slots)
    let turn = (TURN_CURSOR.load(Ordering::Relaxed) % 7) as usize;
    if turn != stage as usize {
        // Fallback: if Resolve/other stage isn't firing for >2.5s, allow advance
        if now < next_srv + 2_500 {
            return None;
        }
    }
    TURN_CURSOR.fetch_add(1, Ordering::Relaxed);
    SRV_NEXT_MS.store(now + 650, Ordering::Relaxed);
    let idx = STAGE_CURSORS[stage as usize].fetch_add(1, Ordering::Relaxed) as usize;
    Some(idx)
}

pub(crate) fn resolve_probe_step() -> (bool, bool, usize, u32) {
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let cur = *read(&PAIR_PENDING);
    if let Some(p) = cur {
        if p.stage == 1 {
            return (true, true, 0, p.seq);
        }
        return (false, false, 0, 0);
    }
    if read(&PENDING).is_some() {
        return (false, false, 0, 0);
    }
    let next_pair = PAIR_NEXT_MS.load(Ordering::Relaxed);
    if now >= next_pair && now >= 12_000 {
        let seq = PAIR_SEQ.fetch_add(1, Ordering::Relaxed) as u32 + 1;
        PAIR_NEXT_MS.store(now + 22_000, Ordering::Relaxed);
        return (true, false, 0, seq);
    }
    let next_srv = SRV_NEXT_MS.load(Ordering::Relaxed);
    if now >= next_srv && now >= 13_500 {
        let turn = (TURN_CURSOR.load(Ordering::Relaxed) % 7) as usize;
        if turn == 6 || now >= next_srv + 2_500 {
            TURN_CURSOR.fetch_add(1, Ordering::Relaxed);
            SRV_NEXT_MS.store(now + 650, Ordering::Relaxed);
            let idx = SRV_CURSOR.fetch_add(1, Ordering::Relaxed) as usize;
            return (false, false, idx + 1, 0);
        }
    }
    (false, false, 0, 0)
}

pub(crate) fn resolve_pair_f0(seq: u32, view: &View) {
    *lock(&PAIR_PENDING) = Some(PairPending {
        seq,
        width: view.width,
        height: view.height,
        packed: Role::Resolve.packed(),
        stage: 1,
        at: Instant::now(),
    });
}

pub(crate) fn resolve_pair_f1() {
    let mut g = lock(&PAIR_PENDING);
    if let Some(p) = g.as_mut() {
        p.stage = 2;
        p.at = Instant::now();
    }
}

pub(crate) fn resolve_srv_grabbed(tag: &'static str, slot_off: u32, va: u64, view: &View, packed: bool) {
    let count = GRABS.fetch_add(1, Ordering::Relaxed) + 1;
    *lock(&PENDING) = Some(Pending {
        role: Role::Resolve,
        width: view.width,
        height: view.height,
        depth: 1,
        packed,
        count: count as u32,
        at: Instant::now(),
        srv_slot: Some((tag, slot_off, va)),
    });
}

static START: OnceLock<Instant> = OnceLock::new();
static LAST_GRAB: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
static GRABS: AtomicU64 = AtomicU64::new(0);
static PENDING: RwLock<Option<Pending>> = RwLock::new(None);

/// Whether the role's buffer is copied out at this dispatch: at most every [`DUMP_EVERY`], each
/// role in its own stretch of that time (no copy lands over another before it is written out).
pub(crate) fn grab_due(role: Role) -> bool {
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let every = DUMP_EVERY.as_millis() as u64;
    let stretch = every / COUNT as u64;
    if stretch == 0 || now / stretch % COUNT as u64 != role.index() as u64 {
        return false;
    }
    let last = LAST_GRAB[role.index()].load(Ordering::Relaxed);
    if now.saturating_sub(last) < every {
        return false;
    }
    LAST_GRAB[role.index()].store(now, Ordering::Relaxed);
    true
}

/// A copy of the role's buffer was recorded; it is written out by [`report`].
pub(crate) fn grabbed(role: Role, view: &View) {
    let count = GRABS.fetch_add(1, Ordering::Relaxed) + 1;
    *lock(&PENDING) = Some(Pending {
        role,
        width: view.width,
        height: view.height,
        depth: view.depth,
        packed: role.packed(),
        count: count as u32,
        at: Instant::now(),
        srv_slot: None,
    });
}

/// Once a frame, at the present: the buffer copied out last is written to its file.
pub(crate) fn report() {
    let pair = {
        let mut g = lock(&PAIR_PENDING);
        match g.as_ref().filter(|p| p.stage == 2 && p.at.elapsed() >= DUMP_SETTLE) {
            Some(ready) => {
                let copy = *ready;
                *g = None;
                Some(copy)
            }
            None => None,
        }
    };
    if let Some(pair) = pair {
        if let Some(folder) = set().and_then(|set| set.dump.clone()) {
            if let Err(why) = crate::vk::VkContext::global().and_then(|ctx| ctx.wait_idle()) {
                tracing::warn!(?why, "AMBIENT: pair wait_idle failed");
            } else {
                let texel = if pair.packed { 4usize } else { 12 };
                let texels = pair.width as usize * pair.height as usize;
                if let Some(bytes) = texels.checked_mul(texel).filter(|b| *b <= GRAB_HALF) {
                    for (at, tag) in [(GRAB_AT, "F0"), (GRAB_AT + GRAB_HALF, "F1")] {
                        let path = folder.join(format!(
                            "resolve-pair-{:02}-{tag}-{}x{}x1.{}",
                            pair.seq, pair.width, pair.height, if pair.packed { "u32" } else { "f32" }
                        ));
                        let data = unsafe { std::slice::from_raw_parts(at as *const u8, bytes) };
                        let _ = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, data));
                        tracing::info!(path = %path.display(), bytes, "AMBIENT: a light buffer is copied out");
                    }
                }
            }
        }
    }
    let pending = {
        let pending = lock(&PENDING);
        match pending.as_ref().filter(|p| p.at.elapsed() >= DUMP_SETTLE) {
            Some(ready) => *ready,
            None => return,
        }
    };
    *lock(&PENDING) = None;
    let Some(folder) = set().and_then(|set| set.dump.clone()) else { return };
    if let Err(why) = crate::vk::VkContext::global().and_then(|ctx| ctx.wait_idle()) {
        tracing::warn!(?why, "AMBIENT: the card could not be waited for: a buffer is not copied out");
        return;
    }
    let texel = if pending.packed { 4usize } else { 12 };
    let texels = pending.width as usize * pending.height as usize * pending.depth as usize;
    let Some(bytes) = texels.checked_mul(texel).filter(|bytes| *bytes <= GRAB_HALF) else {
        tracing::warn!(role = ?pending.role, texels, "AMBIENT: a buffer is too large to copy out");
        return;
    };
    if let Some((tag, slot_off, va)) = pending.srv_slot {
        let path = folder.join(format!(
            "probe-{}-{:02}-slot{:03}-va{:x}-{}x{}x1.{}",
            tag,
            pending.count,
            slot_off,
            va,
            pending.width,
            pending.height,
            if pending.packed { "u32" } else { "f32" }
        ));
        let data = unsafe { std::slice::from_raw_parts(GRAB_AT as *const u8, bytes) };
        match std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, data)) {
            Ok(()) => tracing::info!(path = %path.display(), bytes, "AMBIENT: a light buffer is copied out"),
            Err(why) => tracing::warn!(%why, path = %path.display(), "AMBIENT: a light buffer could not be written"),
        }
        return;
    }
    // The buffer as the title left it, and as the passes left it.
    for (at, state) in [(GRAB_AT, ""), (GRAB_AT + GRAB_HALF, "After")] {
        let path = folder.join(format!(
            "ambient-{:02}-{:?}{state}-{}x{}x{}.{}",
            pending.count,
            pending.role,
            pending.width,
            pending.height,
            pending.depth,
            if pending.packed { "u32" } else { "f32" }
        ));
        let data = unsafe { std::slice::from_raw_parts(at as *const u8, bytes) };
        match std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, data)) {
            Ok(()) => tracing::info!(path = %path.display(), bytes, "AMBIENT: a light buffer is copied out"),
            Err(why) => tracing::warn!(%why, path = %path.display(), "AMBIENT: a light buffer could not be written"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `PENGVIN_AMBIENT_SHADE`: the default `1.0, 0.6`, each field overwritten only by a
    /// finite parse.
    #[test]
    fn shade_parses() {
        assert_eq!(parse_shade(""), [1.0, 0.6]);
        assert_eq!(parse_shade("0.5,2"), [0.5, 2.0]);
        assert_eq!(parse_shade("0"), [0.0, 0.6]);
        assert_eq!(parse_shade(" 1.5 , 0.25 "), [1.5, 0.25]);
        assert_eq!(parse_shade("x,inf"), [1.0, 0.6]);
        assert_eq!(parse_shade("NaN,3"), [1.0, 3.0]);
    }

    /// The depth view rule: a depth format of the image's size, never a stencil-typeless one.
    #[test]
    fn depth_view_rule() {
        // 40: DXGI_FORMAT_D32_FLOAT; 28: DXGI_FORMAT_R8G8B8A8_UNORM; 118/119: the stencil typeless pair.
        assert!(depth_view_ok(40, 1920, 1080, 1920, 1080));
        assert!(!depth_view_ok(40, 1280, 720, 1920, 1080));
        assert!(!depth_view_ok(28, 1920, 1080, 1920, 1080));
        assert!(!depth_view_ok(118, 1920, 1080, 1920, 1080));
        assert!(!depth_view_ok(119, 1920, 1080, 1920, 1080));
    }

    #[test]
    fn resolve_depth_view_real_then_stencil() {
        // A depth record at image size: pick a dxgi whose vk code round-trips
        // through dxgi_of and that depth_view_ok accepts (aliasing-safe).
        let code = (1..=130u32)
            .find(|&d| {
                let c = crate::d3d12x::backend::dxgi_to_vk_format(d) & 0x1FF;
                dxgi_of(c) == d && depth_view_ok(d, 1920, 1080, 1920, 1080)
            })
            .map(|d| crate::d3d12x::backend::dxgi_to_vk_format(d) & 0x1FF)
            .expect("a round-tripping depth dxgi exists");
        let va = 0x1234_0000u64;
        let mut words = [0u32; 8];
        words[0] = (va >> 8) as u32;
        words[1] = (code << 20) | ((1080u32 - 1) & 0x3) << 30;
        // width 1920: low 2 bits of (1920-1) ride in words[1] top, rest in words[2] low 12.
        words[1] = (code << 20) | (((1920u32 - 1) & 0x3) << 30);
        words[2] = (((1920u32 - 1) >> 2) & 0xFFF) | (((1080u32 - 1) & 0x3FFF) << 14);
        let got = resolve_depth_view(&words, None, 1920, 1080);
        assert!(matches!(got, DepthView::Real(v, _) if v.va == va), "{got:?}");
        assert!(depth_on());
        // Wrong size -> stencil fallback, depth off again.
        let mut small = words;
        small[1] = (code << 20) | (((1280u32 - 1) & 0x3) << 30);
        small[2] = (((1280u32 - 1) >> 2) & 0xFFF) | (((720u32 - 1) & 0x3FFF) << 14);
        let got2 = resolve_depth_view(&small, None, 1920, 1080);
        assert!(matches!(got2, DepthView::Stencil), "{got2:?}");
        assert!(!depth_on());
    }

    #[test]
    fn companion_depth_finds_the_plane_beside_the_stencil() {
        // Self-calibrating (dxgi_of first-match aliasing): pick a stencil dxgi
        // that round-trips and its depth pairing that also fits the image size.
        let pair = [(118u32, 47u32), (119, 46)].into_iter().find(|&(s, d)| {
            dxgi_of(crate::d3d12x::backend::dxgi_to_vk_format(s) & 0x1FF) == s
                && dxgi_of(crate::d3d12x::backend::dxgi_to_vk_format(d) & 0x1FF) == d
                && depth_view_ok(d, 1920, 1080, 1920, 1080)
        });
        let Some((stencil_dxgi, depth_dxgi)) = pair else {
            // No round-tripping pair in this build's format table: nothing to search.
            return;
        };
        let va = 0x2345_0000u64;
        let rec = |va: u64, dxgi: u32, w: u32, h: u32| {
            let code = crate::d3d12x::backend::dxgi_to_vk_format(dxgi) & 0x1FF;
            let mut words = [0u32; 8];
            words[0] = (va >> 8) as u32;
            words[1] = (code << 20) | (((w - 1) & 0x3) << 30);
            words[2] = (((w - 1) >> 2) & 0xFFF) | (((h - 1) & 0x3FFF) << 14);
            words
        };
        let stencil = rec(va, stencil_dxgi, 1920, 1080);
        let companion = rec(va, depth_dxgi, 1920, 1080);
        let wrong_va = rec(va + 0x1000, depth_dxgi, 1920, 1080);
        let found = companion_depth(&stencil, [wrong_va, companion], 1920, 1080);
        assert!(found.is_some_and(|(w, v)| w == companion && v.va == va), "{found:?}");
        assert!(companion_depth(&stencil, [wrong_va], 1920, 1080).is_none());
        let wrong_size = rec(va, depth_dxgi, 1280, 720);
        assert!(companion_depth(&stencil, [wrong_size], 1920, 1080).is_none());
    }

    #[test]
    fn amd_depth_codes_map_and_companion_matches_allocation() {
        assert_eq!(dxgi_of(5), 118);
        assert_eq!(dxgi_of(22), 47);
        assert!(!depth_view_ok(118, 1920, 1080, 1920, 1080));
        let rec = |va: u64, code: u32, w: u32, h: u32| {
            let mut words = [0u32; 8];
            words[0] = (va >> 8) as u32;
            words[1] = (code << 20) | (((w - 1) & 0x3) << 30);
            words[2] = (((w - 1) >> 2) & 0xFFF) | (((h - 1) & 0x3FFF) << 14);
            words
        };
        let va = 0x3456_0000u64;
        // AMD 5 stencil beside AMD 22 depth at the same address: companion found.
        let stencil = rec(va, 5, 1920, 1080);
        let companion = rec(va, 22, 1920, 1080);
        let found = companion_depth(&stencil, [companion], 1920, 1080);
        assert!(found.is_some_and(|(w, v)| w == companion && v.va == va && v.dxgi == 47), "{found:?}");
        // Same-allocation gate: a different address with no tracked allocation misses.
        let elsewhere = rec(va + 0x1000, 22, 1920, 1080);
        assert!(companion_depth(&stencil, [elsewhere], 1920, 1080).is_none());
        // AMD code 13 is never a depth sample, directly or as companion.
        let thirteen = rec(va, 13, 1920, 1080);
        assert!(depth_fits(&thirteen, 1920, 1080).is_none());
        assert!(companion_depth(&stencil, [thirteen], 1920, 1080).is_none());
        // AMD 22 fits as a direct depth record; AMD 5 (stencil) does not.
        assert!(depth_fits(&companion, 1920, 1080).is_some());
        assert!(depth_fits(&stencil, 1920, 1080).is_none());
    }

    /// S4: Args layout (128B, depth_sharp at 96) and the depth passes validate
    /// with OpIEqual typed bool (the seen() is_zero compare), both variants.
    #[test]
    fn args_layout_and_depth_pass_spirv_validate() {
        assert_eq!(std::mem::size_of::<Args>(), 128);
        assert_eq!(std::mem::offset_of!(Args, depth_at), 88);
        assert_eq!(std::mem::offset_of!(Args, depth_sharp), 96);
        fn spirv_val(words: &[u32]) {
            use std::io::Write;
            use std::process::{Command, Stdio};
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let mut child = match Command::new("spirv-val")
                .args(["--target-env", "vulkan1.3", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(c) => c,
                Err(_) => return,
            };
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(&bytes).unwrap();
            }
            let out = child.wait_with_output().unwrap();
            // Stock spirv-val rejects the non-standard RADV.raw_desc import
            // every ambient pass carries; that one error is expected here
            // (the patched driver accepts it), anything else is a failure.
            let stderr = String::from_utf8_lossy(&out.stderr);
            let errs: Vec<&str> = stderr.lines().filter(|l| l.contains("error:")).collect();
            assert!(
                out.status.success() || (!errs.is_empty() && errs.iter().all(|l| l.contains("RADV.raw_desc"))),
                "spirv-val failed:
{stderr}"
            );
        }
        fn assert_iequal_bool(words: &[u32]) {
            let mut bool_ids = Vec::new();
            let mut i = 5;
            while i < words.len() {
                let word = words[i];
                let (op, wc) = (word & 0xFFFF, (word >> 16) as usize);
                assert!(wc > 0 && i + wc <= words.len(), "walk desync at {i}");
                if op == 20 {
                    bool_ids.push(words[i + 1]);
                }
                i += wc;
            }
            assert!(!bool_ids.is_empty(), "no OpTypeBool in module");
            // Vector compares legitimately return vec-of-bool.
            let mut i = 5;
            while i < words.len() {
                let word = words[i];
                let (op, wc) = (word & 0xFFFF, (word >> 16) as usize);
                if op == 23 && bool_ids.contains(&words[i + 2]) {
                    bool_ids.push(words[i + 1]);
                }
                i += wc;
            }
            let mut i = 5;
            let mut seen_iequal = false;
            while i < words.len() {
                let word = words[i];
                let (op, wc) = (word & 0xFFFF, (word >> 16) as usize);
                if op == u32::from(super::spv::OP_I_EQUAL) {
                    seen_iequal = true;
                    assert!(bool_ids.contains(&words[i + 1]), "OpIEqual result type is not bool");
                }
                i += wc;
            }
            assert!(seen_iequal, "no OpIEqual in module");
        }
        for with_depth in [true, false] {
            let raised = super::passes::raise(false, 0.45, 0.15, true, with_depth, 1.0, 0.6);
            spirv_val(&raised);
            assert_iequal_bool(&raised);
        }
        for with_depth in [true, false] {
            spirv_val(&super::passes::place(with_depth));
            spirv_val(&super::passes::gather(with_depth));
        }
    }

    /// Every pass's SPIR-V is written where `PENGVIN_AMBIENT_SPV` names, to be checked by `spirv-val`.
    #[test]
    #[ignore]
    fn writes_its_passes() {
        let Ok(folder) = std::env::var("PENGVIN_AMBIENT_SPV") else {
            return;
        };
        for (pass, role) in [
            (Pass::Keep, Role::Radiance),
            (Pass::Mean, Role::Radiance),
            (Pass::Guard, Role::Reflect),
            (Pass::Volume, Role::Air),
            (Pass::Volume, Role::Alpha),
            (Pass::Grab, Role::Radiance),
            (Pass::Grab, Role::Reflect),
            (Pass::Grab, Role::Resolve),
            (Pass::Grab, Role::Air),
            (Pass::Grab, Role::Alpha),
            (Pass::Place, Role::Resolve),
            (Pass::Gather, Role::Resolve),
            (Pass::Raise, Role::Resolve),
            (Pass::Bound, Role::Resolve),
            (Pass::Green, Role::Radiance),
        ] {
            let words = words(pass, role);
            let path = std::path::Path::new(&folder).join(format!("{pass:?}-{role:?}.spv"));
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            std::fs::write(&path, bytes).unwrap();
            println!("{} {:?} {:?} {} words", path.display(), pass, role, words.len());
        }
    }
}
