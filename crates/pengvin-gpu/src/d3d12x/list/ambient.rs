//! The passes of `d3d12x::ambient`, recorded right after the dispatches of the title's programs that
//! keep a light buffer (`CommandList::ambient_after`).

use super::{CommandList, param_set, pipeline, spill_start};
use crate::d3d12x::ambient::{self, Args, Pass, Role, View};
use crate::d3d12x::backend;
use crate::d3d12x::barriers;
use crate::d3d12x::{RootLayout, RootLocation, crumbs};
use crate::object::This;
use pengvin_shader::native::{ResourceType, RootType};

/// Boot-trace gate (RT-init investigation): `PENGVIN_RT_TRACE` set and not
/// "0" enables trace lines. Default off: no behavior change.
fn rt_trace() -> bool {
    match std::env::var("PENGVIN_RT_TRACE") {
        Ok(v) => {
            let v = v.trim();
            !v.is_empty() && v != "0"
        }
        Err(_) => false,
    }
}

/// VA-consumer tracer state (env-gated PENGVIN_VA_TRACE): last
/// TemporalResolve output VAs, per-cycle logged binding keys, and the
/// first-consumer dump flag (reset on each Resolve dispatch).
static VA_RESOLVE_VAS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
static VA_LOGGED: std::sync::Mutex<Vec<(u32, u32, u64)>> = std::sync::Mutex::new(Vec::new());
static VA_FIRST_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static VA_CYCLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// First-consumer grab stashed by va_trace_dispatch (host-side reads
/// only), executed by va_trace_first_grabs after quiesce+barriers in
/// ambient_after. Run57: pre-barrier grabs with unbounded output
/// dims lost the device at ExecuteCommandLists.
struct VaFirstGrab {
    prog_id: u32,
    slot: u32,
    words: [u32; 8],
    input: View,
    outputs: Vec<[u32; 8]>,
}
static VA_FIRST_PENDING: std::sync::Mutex<Vec<VaFirstGrab>> = std::sync::Mutex::new(Vec::new());
/// Per-grab pair sequence (VA_CYCLE is per-Resolve-cycle; chain
/// hops within one cycle need distinct pair files).
static VA_GRAB_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1000);

/// Forward eye/cornea PS programs (native dump ids + DEFECT_B_TARGETS
/// baked ids): logged on every draw dispatch (see va_trace_watch) so a
/// Dorm+Diner run names the production eye PS ids and their SRV binds.
const VA_WATCH: &[u32] = &[0x506542ca, 0x5e092e0e, 0xa85185e4, 0x1d51be22, 0x732f7fee, 0x3de8d7d3];

pub(crate) fn va_trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("PENGVIN_VA_TRACE").is_some_and(|v| !v.is_empty() && v != "0")
    })
}

impl CommandList {
    /// A dispatch of the title's is recorded (after the last of an indirect execution's). Where its
    /// program keeps a light buffer, the buffer is bounded now (`d3d12x::ambient`).
    pub(super) fn ambient_after(&mut self) {
        if !ambient::on() || self.cmd == 0 {
            return;
        }
        let Some(pso) = pipeline::inspect(self.compute.pso as This).filter(|p| p.compute) else {
            return;
        };
        let prog_id = pso.program_ids()[0];
        if va_trace_on() {
            self.va_trace_dispatch(pso, prog_id);
        }
        if ambient::resolve_probe()
            && ambient::dumping()
            && let Some(stage) = ambient::probe_stage_of(prog_id)
        {
            self.ambient_probe_stage_after(pso, stage);
            return;
        }
        let role = ambient::role_of(prog_id);
        let has_va_first = va_trace_on()
            && !VA_FIRST_PENDING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty();
        if role.is_none() && !has_va_first {
            return;
        }
        let (words, view) = match role {
            Some(r) => match self.ambient_view(pso, r) {
                Some(wv) => wv,
                None if !has_va_first => return,
                None => ([0; 8], View { va: 0, width: 0, height: 0, depth: 1, dxgi: 0 }),
            },
            None => ([0; 8], View { va: 0, width: 0, height: 0, depth: 1, dxgi: 0 }),
        };
        if va_trace_on() && role == Some(Role::Resolve) {
            // New Resolve output VA: opens a new trace cycle.
            {
                let mut vas = VA_RESOLVE_VAS.lock().unwrap_or_else(|e| e.into_inner());
                if !vas.contains(&view.va) {
                    vas.push(view.va);
                    if vas.len() > 8 {
                        vas.remove(0);
                    }
                }
            }
            VA_LOGGED.lock().unwrap_or_else(|e| e.into_inner()).clear();
            VA_FIRST_DONE.store(false, std::sync::atomic::Ordering::Relaxed);
            VA_CYCLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let Some(vk) = backend::get() else {
            return;
        };
        let (level, most) = ambient::light();
        // Depth view for the v2 passes: resolved from the Resolve program's own
        // depth places before any pass is recorded, so `depth_on()` and the baked
        // with_depth emission settle on the first frame. Off (v2 stand-in not
        // raising/bounding): no call, depth_at stays 0 - byte-identical legacy.
        let mut depth_sharp = [0u32; 8];
        let depth_at = if role == Some(Role::Resolve) && (ambient::raising() || ambient::bound_only()) {
            let layout = self.compute_layout.as_deref();
            let depth_words = layout
                .and_then(|layout| self.ambient_param_table(layout, ambient::DEPTH.0 as usize))
                .and_then(|table| self.ambient_words(table, ambient::DEPTH.1));
            let true_words = if ambient::true_depth() {
                layout
                    .and_then(|layout| self.ambient_param_table(layout, ambient::TRUE_DEPTH.0 as usize))
                    .and_then(|table| self.ambient_words(table, ambient::TRUE_DEPTH.1))
            } else {
                None
            };
            // Direct places first (TRUE_DEPTH precedence kept, as resolve_depth_view
            // applies it); only when neither fits, search the program's SRV tables
            // for the depth plane beside the stencil plane (Leonida's companion).
            let direct = if ambient::true_depth() {
                true_words
                    .as_ref()
                    .filter(|w| ambient::depth_fits(w, view.width, view.height).is_some())
                    .map(|w| *w)
                    .or_else(|| depth_words.filter(|w| ambient::depth_fits(w, view.width, view.height).is_some()))
            } else {
                depth_words.filter(|w| ambient::depth_fits(w, view.width, view.height).is_some())
            };
            let chosen = direct.or_else(|| {
                let stencil_words = depth_words?;
                let Some(crate::d3d12x::crumbs::Shaders::Compute(program)) = pso.shaders() else {
                    return None;
                };
                let mut candidates: Vec<[u32; 8]> = Vec::new();
                for res in program
                    .used
                    .iter()
                    .filter(|r| r.kind == ResourceType::Srv && r.root == RootType::Table)
                {
                    let Some(table) = self.ambient_word_table(res.user_data as usize) else {
                        continue;
                    };
                    let views = (u32::from(res.dwords) / 8).max(1);
                    for i in 0..views {
                        let offset = res.table_offset_dwords + i * 8;
                        if offset == ambient::DEPTH.1 && res.slot == ambient::DEPTH.0 {
                            continue;
                        }
                        if let Some(w) = self.ambient_words(table, offset) {
                            candidates.push(w);
                        }
                    }
                }
                let found = ambient::companion_depth(&stencil_words, candidates.clone(), view.width, view.height);
                if rt_trace() {
                    static SAID_SEARCH: std::sync::Once = std::sync::Once::new();
                    SAID_SEARCH.call_once(|| {
                        let stencil_info = ambient::parse_record_raw(&stencil_words)
                            .map(|(v, _)| format!("va={:#x} dxgi={} {}x{}", v.va, v.dxgi, v.width, v.height))
                            .unwrap_or_else(|| "unparseable".to_string());
                        let mut parts: Vec<String> = Vec::new();
                        for (j, w) in candidates.iter().take(8).enumerate() {
                            match ambient::parse_record_raw(w) {
                                Some((v, _)) => parts.push(format!(
                                    "[{j}] va={:#x} dxgi={} {}x{} ok={} size={}",
                                    v.va,
                                    v.dxgi,
                                    v.width,
                                    v.height,
                                    ambient::depth_fits(w, view.width, view.height).is_some(),
                                    (v.width, v.height) == (view.width, view.height)
                                )),
                                None => parts.push(format!("[{j}] unparseable")),
                            }
                        }
                        tracing::info!(
                            "RT_TRACE companion search: scanned={} stencil({}) chosen={} candidates: {}",
                            candidates.len(),
                            stencil_info,
                            found.is_some(),
                            parts.join(" | ")
                        );
                        // Record-word evidence: stencil + every size-matching candidate.
                        let rec = |label: &str, w: &[u32; 8]| {
                            match ambient::parse_record_raw(w) {
                                Some((v, code)) => tracing::info!(
                                    "RT_TRACE record {}: va={:#x} dxgi={} code={} {}x{} words01={:08x} {:08x} va_end4={:#x} va_end8={:#x}",
                                    label,
                                    v.va,
                                    v.dxgi,
                                    code,
                                    v.width,
                                    v.height,
                                    w[0],
                                    w[1],
                                    v.va + u64::from(v.width) * u64::from(v.height) * 4,
                                    v.va + u64::from(v.width) * u64::from(v.height) * 8
                                ),
                                None => tracing::info!(
                                    "RT_TRACE record {}: unparseable words01={:08x} {:08x}",
                                    label,
                                    w[0],
                                    w[1]
                                ),
                            }
                        };
                        rec("stencil", &stencil_words);
                        for (j, w) in candidates.iter().enumerate() {
                            if ambient::parse_record_raw(w)
                                .is_some_and(|(v, _)| (v.width, v.height) == (view.width, view.height))
                            {
                                rec(&format!("cand{j}"), w);
                            }
                        }
                    });
                }
                let (words, _view) = found?;
                static SAID_COMPANION: std::sync::Once = std::sync::Once::new();
                SAID_COMPANION.call_once(|| {
                    tracing::info!("AMBIENT: the indirect light's stand-in reads the depth plane beside the stencil plane");
                });
                Some(words)
            });
            match chosen {
                Some(words) => match ambient::resolve_depth_view(&words, None, view.width, view.height) {
                    ambient::DepthView::Real(resolved, sharp) => {
                        depth_sharp = sharp;
                        resolved.va
                    }
                    ambient::DepthView::Stencil => 0,
                },
                None => match ambient::resolve_depth_view(
                    &depth_words.unwrap_or([0; 8]),
                    true_words.as_ref(),
                    view.width,
                    view.height,
                ) {
                    ambient::DepthView::Real(resolved, sharp) => {
                        depth_sharp = sharp;
                        resolved.va
                    }
                    ambient::DepthView::Stencil => 0,
                },
            }
        } else {
            0
        };
        if depth_at != 0 {
            static DEPTH_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let hits = DEPTH_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if hits == 1 {
                tracing::info!(
                    "AMBIENT depth_sharp first real hit w0..w7: {:08x} {:08x} {:08x} {:08x} {:08x} {:08x} {:08x} {:08x} (depth_at={depth_at:#x})",
                    depth_sharp[0], depth_sharp[1], depth_sharp[2], depth_sharp[3],
                    depth_sharp[4], depth_sharp[5], depth_sharp[6], depth_sharp[7]
                );
            } else if hits % 1000 == 0 {
                tracing::info!("AMBIENT depth_sharp real records (Resolve dispatches with real depth bound): {hits}");
            }
            if hits == 64 {
                // S4 seen() probe readback (once): slots sampled by Raise threads.
                let mut raw = [0u8; 256];
                if crumbs::peek(ambient::PROBE_AT as u64, &mut raw) {
                    let mut pass = 0u32;
                    let mut zero = 0u32;
                    let mut garbage = 0u32;
                    let mut unwritten = 0u32;
                    let mut samples = Vec::new();
                    for slot in 0..16 {
                        let words: [u32; 4] = std::array::from_fn(|i| u32::from_le_bytes(raw[slot * 16 + i * 4..slot * 16 + i * 4 + 4].try_into().unwrap()));
                        if words.iter().all(|&x| x == 0x7fc0_0000) {
                            unwritten += 1;
                            continue;
                        }
                        let f: [f32; 4] = std::array::from_fn(|i| f32::from_bits(words[i]));
                        let (raw_d, z_m, px, py) = (f[0], f[1], f[2], f[3]);
                        let cls = if raw_d == 0.0 {
                            zero += 1;
                            "zero"
                        } else if raw_d.is_nan() || raw_d.is_infinite() || !(0.0..=1.0).contains(&raw_d) || !z_m.is_finite() || !(0.5..=25.0).contains(&z_m) {
                            garbage += 1;
                            "garbage"
                        } else {
                            pass += 1;
                            "pass"
                        };
                        if samples.len() < 4 {
                            samples.push(format!("slot{slot}={cls} raw={raw_d} z={z_m} at=({px},{py})"));
                        }
                    }
                    tracing::info!("AMBIENT depth probe readback (hit 64 snapshot): pass={pass} zero={zero} garbage={garbage} unwritten={unwritten} samples: {}", samples.join(" "));
                } else {
                    tracing::warn!("AMBIENT depth probe readback: peek failed");
                }
            }
        }
        let args = Args {
            sharp: words,
            width: view.width,
            height: view.height,
            depth: view.depth,
            cells: ambient::CELLS_AT as u64,
            out: ambient::GRAB_AT as u64,
            cap: role.map_or(0.0, ambient::cap),
            follow: ambient::FOLLOW,
            level,
            most,
            points: ambient::POINTS_AT as u64,
            depth_at,
            depth_sharp,
        };
        // What the title's program wrote is complete before the passes read it, and what they wrote
        // before anything of the title's reads it.
        self.quiesce();
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT | backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
        );
        if va_trace_on() {
            self.va_trace_first_grabs(vk);
        }
        if role.is_none() {
            barriers::emit(
                self.cmd,
                backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
                backend::VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                backend::VK_ACCESS_2_MEMORY_READ_BIT | backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
            );
            self.compute_clobbered();
            return;
        }
        let role = role.unwrap();
        let groups = ambient::groups(role, &view);
        let suppress_normal_grab = ambient::resolve_probe()
            && role != Role::Air
            && !(role == Role::Radiance && ambient::probe_radiance_once_due());
        let grabbed = !suppress_normal_grab
            && ambient::dumping()
            && ambient::grab_due(role)
            && self.ambient_run(vk, Pass::Grab, role, &args, groups);
        if ambient::resolve_probe() && role == Role::Resolve && ambient::dumping() {
            let (do_pair, is_f1, srv_slot_1based, seq) = ambient::resolve_probe_step();
            if do_pair {
                self.ambient_log_resolve_bindings(pso, if is_f1 { "F1" } else { "F0" }, seq);
                if !is_f1 {
                    if self.ambient_run(vk, Pass::Grab, role, &args, groups) {
                        ambient::resolve_pair_f0(seq, &view);
                    }
                } else {
                    let f1_args = Args { out: (ambient::GRAB_AT + ambient::GRAB_HALF) as u64, ..args };
                    if self.ambient_run(vk, Pass::Grab, role, &f1_args, groups) {
                        ambient::resolve_pair_f1();
                    }
                }
            } else if srv_slot_1based > 0 {
                self.ambient_grab_resolve_srv(vk, pso, srv_slot_1based - 1, &args);
            }
        }
        match role {
            Role::Radiance => {
                let kept = self.ambient_run(vk, Pass::Keep, role, &args, [8, 9, 1])
                    && self.ambient_run(vk, Pass::Mean, role, &args, [1, 1, 1]);
                if kept {
                    ambient::kept_now();
                }
                if ambient::green_radiance() {
                    static SAID_GREEN: std::sync::Once = std::sync::Once::new();
                    SAID_GREEN.call_once(|| {
                        tracing::info!("AMBIENT: overwriting CS_CacheScreenSpaceRadiance with constant (0.0, 2.0, 0.0)");
                    });
                    self.ambient_run(vk, Pass::Green, role, &args, groups);
                }
            }
            Role::Reflect | Role::Air | Role::Alpha => {
                let pass = if role == Role::Reflect { Pass::Guard } else { Pass::Volume };
                self.ambient_run(vk, pass, role, &args, groups);
            }
            // The estimate is worked out from the light around, which the radiance's program keeps:
            // until it has, the diffuse light stays as the title keeps it.
            Role::Resolve if ambient::raising() => {
                self.ambient_run(vk, Pass::Place, role, &args, [8, 9, 1]);
                self.ambient_run(vk, Pass::Gather, role, &args, [20, 45, 1]);
                // Where the title's own rays find something, its own light is right where it is the
                // lower: only bounded then.
                let pass = if ambient::bound_only() { Pass::Bound } else { Pass::Raise };
                self.ambient_run(vk, pass, role, &args, groups);
            }
            Role::Resolve => {}
        }
        // The buffer as the passes left it, beside the copy of it as the title left it.
        if grabbed {
            let after = Args { out: (ambient::GRAB_AT + ambient::GRAB_HALF) as u64, ..args };
            self.ambient_run(vk, Pass::Grab, role, &after, groups);
            ambient::grabbed(role, &view);
        }
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            backend::VK_ACCESS_2_MEMORY_READ_BIT | backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
        );
        self.compute_clobbered();
    }

    /// A pass over the buffer. A barrier follows it, so that the next pass sees what it wrote.
    fn ambient_run(&mut self, vk: &backend::VkBackend, pass: Pass, role: Role, args: &Args, groups: [u32; 3]) -> bool {
        let Some(bound) = ambient::bound(pass, role) else {
            return false;
        };
        vk.descriptors.bind(self.cmd, backend::VK_PIPELINE_BIND_POINT_COMPUTE, vk.pipeline_layout);
        bound.bind(vk, self.cmd);
        unsafe {
            (vk.fns.cmd_push_constants)(
                self.cmd,
                vk.pipeline_layout,
                backend::VK_SHADER_STAGE_ALL,
                0,
                std::mem::size_of::<Args>() as u32,
                std::ptr::from_ref(args).cast(),
            );
            (vk.fns.cmd_dispatch)(self.cmd, groups[0].max(1), groups[1].max(1), groups[2].max(1));
        }
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT | backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
        );
        true
    }

    /// The buffer the role's program binds: the record at the place of its descriptor table where
    /// the reference measured it, else (another root signature) the first record of the program's
    /// unordered-access tables that names a texture of the title's. Said once per role whether it
    /// was found.
    fn ambient_view(&self, pso: &pipeline::PipelineState, role: Role) -> Option<([u32; 8], View)> {
        static SAID: [std::sync::Once; ambient::COUNT] = [const { std::sync::Once::new() }; ambient::COUNT];
        let (param, offset) = role.at();
        let table = self
            .compute_layout
            .as_deref()
            .and_then(|layout| self.ambient_param_table(layout, param));
        let measured = table.and_then(|table| self.ambient_words(table, offset));
        let found = match measured {
            Some(words) => ambient::tsharp_buffer(&words, role).map(|view| (words, view)),
            None => self.ambient_views_of_program(pso, role),
        };
        SAID[role.index()].call_once(|| match &found {
            Some((_, view)) => tracing::info!(
                ?role,
                program = format!("{:08x}", pso.program_ids()[0]),
                at = format!("{param}:{offset}"),
                dxgi = view.dxgi,
                width = view.width,
                height = view.height,
                depth = view.depth,
                va = format!("{:#x}", view.va),
                "AMBIENT: a program that keeps a light buffer is followed"
            ),
            None => tracing::warn!(
                ?role,
                program = format!("{:08x}", pso.program_ids()[0]),
                at = format!("{param}:{offset}"),
                layout = self.compute_layout.is_some(),
                given = param_set(self.compute.given, param),
                table = table.map(|table| format!("{table:#x}")).unwrap_or_default(),
                read = measured.is_some(),
                images = table.map(|table| self.ambient_table_report(table)).unwrap_or_default(),
                "AMBIENT: a program that keeps a light buffer is dispatched, but its buffer is not found"
            ),
        });
        found
    }

    /// Of the records in the unordered-access tables the program's root signature names, the first
    /// that names a texture of the title's.
    fn ambient_views_of_program(&self, pso: &pipeline::PipelineState, role: Role) -> Option<([u32; 8], View)> {
        let Some(crate::d3d12x::crumbs::Shaders::Compute(program)) = pso.shaders() else {
            return None;
        };
        for res in program.used.iter().filter(|res| res.kind == ResourceType::Uav && res.root == RootType::Table) {
            let Some(table) = self.ambient_word_table(res.user_data as usize) else {
                continue;
            };
            let views = (u32::from(res.dwords) / 8).max(1);
            for i in 0..views {
                let Some(words) = self.ambient_words(table, res.table_offset_dwords + i * 8) else {
                    continue;
                };
                if let Some(view) = ambient::tsharp_buffer(&words, role) {
                    return Some((words, view));
                }
            }
        }
        None
    }

    fn ambient_resolve_2d_candidates(
        &self,
        pso: &pipeline::PipelineState,
    ) -> Vec<(&'static str, u32, [u32; 8], View, u32, u32)> {
        let mut out = Vec::new();
        let mut seen_key = Vec::<(u32, u64)>::new();
        let mut scan_table = |tag: &'static str, table: u64, off: u32| {
            let Some(words) = self.ambient_words(table, off) else { return };
            if (words[3] >> 28) != 9 {
                return; // 2D only
            }
            let Some((view, code)) = ambient::parse_record_raw(&words) else { return };
            let known_dxgi = crate::d3d12x::textures::tracked_spanning(view.va)
                .map(|(_, res)| res.format)
                .unwrap_or(0);
            if seen_key.contains(&(off, view.va)) {
                return;
            }
            seen_key.push((off, view.va));
            out.push((tag, off, words, view, code, known_dxgi));
        };
        if let Some(layout) = self.compute_layout.as_deref() {
            for param in 0..layout.params.len() {
                if let Some(table) = self.ambient_param_table(layout, param) {
                    for slot in 0..64u32 {
                        scan_table(if param == 1 { "p1" } else { "p0" }, table, slot * 8);
                    }
                }
            }
        }
        if let Some(crate::d3d12x::crumbs::Shaders::Compute(program)) = pso.shaders() {
            for res in program.used.iter().filter(|r| r.root == RootType::Table) {
                let Some(table) = self.ambient_word_table(res.user_data as usize) else { continue };
                let views = (u32::from(res.dwords) / 8).max(1);
                let tag = match res.kind {
                    ResourceType::Srv => "srv",
                    ResourceType::Uav => "uav",
                    _ => continue,
                };
                for i in 0..views {
                    scan_table(tag, table, res.table_offset_dwords + i * 8);
                }
            }
        }
        out
    }

    fn ambient_log_resolve_bindings(&self, pso: &pipeline::PipelineState, tag: &str, seq: u32) {
        let user_hex: String = self
            .compute_user
            .iter()
            .take(24)
            .enumerate()
            .map(|(i, w)| format!("u{i}={w:08x}"))
            .collect::<Vec<_>>()
            .join(" ");
        let cands = self.ambient_resolve_2d_candidates(pso);
        let desc: String = cands
            .iter()
            .map(|(k, off, words, v, code, kdxgi)| {
                format!(
                    "{k}@{off}:va={:#x}:{}x{}:c{code}:k{kdxgi}:w3={:08x}",
                    v.va, v.width, v.height, words[3]
                )
            })
            .collect::<Vec<_>>()
            .join(" | ");
        tracing::info!(
            seq,
            tag,
            prog = format!("{:08x}", pso.program_ids()[0]),
            user = user_hex,
            images = desc,
            "AMBIENT_RESOLVE_PROBE: bindings"
        );
    }

    fn ambient_grab_resolve_srv(
        &mut self,
        vk: &crate::d3d12x::backend::VkBackend,
        pso: &pipeline::PipelineState,
        idx: usize,
        base_args: &Args,
    ) {
        let cands: Vec<_> = self
            .ambient_resolve_2d_candidates(pso)
            .into_iter()
            .filter(|(_, off, _, v, code, kdxgi)| {
                *off != 176
                    && v.width >= 60
                    && v.height >= 40
                    && v.depth == 1
                    && !crate::d3d12x::backend::dxgi_is_depth(*kdxgi)
                    && *code != 0
                    && v.width.saturating_mul(v.height).saturating_mul(12) <= ambient::GRAB_HALF as u32
            })
            .collect();
        if cands.is_empty() {
            return;
        }
        let focus: Vec<_> = cands
            .iter()
            .filter(|(tag, off, ..)| *tag == "p1" && matches!(*off, 40 | 72 | 88 | 104 | 120 | 192))
            .collect();
        let (_, off, words, view, code, kdxgi) = if !focus.is_empty() {
            focus[idx % focus.len()]
        } else {
            &cands[idx % cands.len()]
        };
        let packed = *code == 20;
        let grab_role = if packed { Role::Resolve } else { Role::Radiance };
        let srv_args = Args {
            sharp: *words,
            width: view.width,
            height: view.height,
            depth: 1,
            out: ambient::GRAB_AT as u64,
            ..*base_args
        };
        let srv_groups = ambient::groups(grab_role, view);
        if self.ambient_run(vk, Pass::Grab, grab_role, &srv_args, srv_groups) {
            tracing::info!(
                off,
                va = format!("{:#x}", view.va),
                w = view.width,
                h = view.height,
                code,
                kdxgi,
                packed,
                "AMBIENT_RESOLVE_PROBE: grabbing candidate SRV"
            );
            ambient::resolve_srv_grabbed("resolve-srv", *off, view.va, view, packed);
        }
    }

    /// VA-consumer trace for one compute dispatch: log every SRV binding
    /// of a recorded TemporalResolve output VA; dump input/output of the
    /// first such consumer in the cycle (see patch_va_consumers.py header).
    fn va_trace_dispatch(&mut self, pso: &pipeline::PipelineState, prog_id: u32) {
        if ambient::role_of(prog_id) == Some(Role::Resolve) {
            return;
        }
        let vas = VA_RESOLVE_VAS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if vas.is_empty() {
            return;
        }
        for (tag, off, words, view, code, kdxgi) in self.ambient_resolve_2d_candidates(pso) {
            if tag == "uav" || !vas.contains(&view.va) {
                continue;
            }
            let key = (prog_id, off, view.va);
            let fresh = {
                let mut logged = VA_LOGGED.lock().unwrap_or_else(|e| e.into_inner());
                if logged.contains(&key) {
                    false
                } else {
                    logged.push(key);
                    true
                }
            };
            if !fresh {
                continue;
            }
            let stage = ambient::probe_stage_of(prog_id).map(|s| s.name()).unwrap_or("-");
            let cycle = VA_CYCLE.load(std::sync::atomic::Ordering::Relaxed);
            tracing::info!(
                cycle,
                prog = format!("{prog_id:08x}"),
                stage,
                slot = off,
                va = format!("{:#x}", view.va),
                dxgi = kdxgi,
                code,
                width = view.width,
                height = view.height,
                "VA_CONSUMER: dispatch binds a TemporalResolve output as SRV"
            );
            { // every fresh candidate stashes (queue drained in va_trace_first_grabs)
                tracing::info!(
                    prog = format!("{prog_id:08x}"),
                    stage,
                    slot = off,
                    va = format!("{:#x}", view.va),
                    dxgi = kdxgi,
                    code,
                    width = view.width,
                    height = view.height,
                    "VA_CONSUMER_FIRST: dumping input/output of first consumer"
                );
                // Stash only (host-side reads); grabs execute after
                // quiesce+barriers in ambient_after (Run57 device lost:
                // pre-barrier grabs + unguarded output dims).
                let mut outputs = Vec::new();
                if let Some(crate::d3d12x::crumbs::Shaders::Compute(program)) = pso.shaders() {
                    for res in program
                        .used
                        .iter()
                        .filter(|r| r.kind == ResourceType::Uav && r.root == RootType::Table)
                    {
                        let Some(table) = self.ambient_word_table(res.user_data as usize) else {
                            continue;
                        };
                        let views = (u32::from(res.dwords) / 8).max(1);
                        for i in 0..views {
                            if let Some(w) = self.ambient_words(table, res.table_offset_dwords + i * 8) {
                                outputs.push(w);
                            }
                        }
                    }
                }
                VA_FIRST_PENDING.lock().unwrap_or_else(|e| e.into_inner()).push(VaFirstGrab {
                    prog_id,
                    slot: off,
                    words,
                    input: view,
                    outputs,
                });
            }
        }
    }

    fn va_trace_first_grabs(&mut self, vk: &backend::VkBackend) {
        let stashes: Vec<VaFirstGrab> = std::mem::take(&mut *VA_FIRST_PENDING.lock().unwrap_or_else(|e| e.into_inner()));
        for stash in stashes {
        let prog_id = stash.prog_id;
        let input = stash.input;
        // Single-hop decode runs (Run69/72: clustered hops overwrite
        // the singleton PAIR_PENDING + GRAB slots; only the last
        // pair survived, with stale F1). Non-target hops advance
        // the chain watchlist host-side only (no GPU grabs).
        let hop_only = std::env::var("PENGVIN_VA_HOP_ONLY")
            .ok()
            .and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok());
        let slot_only = std::env::var("PENGVIN_VA_SLOT_ONLY")
            .ok()
            .and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok());
        if hop_only.is_some_and(|want| want != prog_id) || slot_only.is_some_and(|want| want != stash.slot) {
            for w in &stash.outputs {
                let Some(v) = ambient::tsharp_buffer(w, Role::Resolve) else {
                    continue;
                };
                if v.width != input.width || v.height != input.height {
                    continue;
                }
                {
                    let mut vas = VA_RESOLVE_VAS.lock().unwrap_or_else(|e| e.into_inner());
                    if !vas.contains(&v.va) {
                        vas.push(v.va);
                        if vas.len() > 8 {
                            vas.remove(0);
                        }
                    }
                }
                VA_FIRST_DONE.store(false, std::sync::atomic::Ordering::Relaxed);
                break;
            }
            continue;
        }
        let fits = (input.width as usize)
            .checked_mul(input.height as usize)
            .and_then(|t| t.checked_mul(4))
            .is_some_and(|b| b <= ambient::GRAB_HALF);
        if !fits {
            tracing::warn!(prog = format!("{prog_id:08x}"), width = input.width, height = input.height, "VA_CONSUMER_FIRST: input too large for grab slot, skipped");
            continue;
        }
        let (level, most) = ambient::light();
        let base = Args {
            sharp: stash.words,
            width: input.width,
            height: input.height,
            depth: input.depth,
            cells: ambient::CELLS_AT as u64,
            out: ambient::GRAB_AT as u64,
            cap: 0.0,
            follow: ambient::FOLLOW,
            level,
            most,
            points: ambient::POINTS_AT as u64,
            depth_at: 0,
            depth_sharp: [0; 8],
        };
        let seq = VA_GRAB_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if seq > 1009 {
            // Pairs accumulate ~16 MiB per hop (Run59: 112+ pairs);
            // first cycles x chain hops suffice for localization.
            continue;
        }
        let groups = ambient::groups(Role::Resolve, &input);
        if !self.ambient_run(vk, Pass::Grab, Role::Resolve, &base, groups) {
            continue;
        }
        tracing::info!(prog = format!("{prog_id:08x}"), va = format!("{:#x}", input.va), width = input.width, height = input.height, "VA_CONSUMER_FIRST: grabbed input (pair F0)");
        ambient::resolve_pair_f0(seq, &input);
        for w in &stash.outputs {
            let Some(v) = ambient::tsharp_buffer(w, Role::Resolve) else {
                continue;
            };
            if v.width != input.width || v.height != input.height {
                continue;
            }
            let args = Args { sharp: *w, out: (ambient::GRAB_AT + ambient::GRAB_HALF) as u64, ..base };
            // Same-format (packed) outputs ride the Resolve grab (one
            // word a texel). Float-format outputs (Run59 F1 VA
            // 0x1083e20000: clean f32 under reinterpretation, ~0
            // under 9E5) need the float3 grab (Radiance role,
            // 12 B/texel) to recover G/B; report() writes the
            // first texels*4 bytes (top rows) of it.
            let force_f3 = std::env::var_os("PENGVIN_VA_FORCE_FLOAT3").is_some_and(|v| !v.is_empty() && v != "0");
            let (orole, ogroups) = if !force_f3 && v.dxgi == input.dxgi {
                (Role::Resolve, ambient::groups(Role::Resolve, &v))
            } else {
                (Role::Radiance, ambient::groups(Role::Radiance, &v))
            };
            if self.ambient_run(vk, Pass::Grab, orole, &args, ogroups) {
                tracing::info!(prog = format!("{prog_id:08x}"), va = format!("{:#x}", v.va), width = v.width, height = v.height, dxgi = v.dxgi, "VA_CONSUMER_FIRST: grabbed output (pair F1)");
                ambient::resolve_pair_f1();
                // Chain walk: watch this output VA so the next
                // consumer binding it triggers its own first-grab
                // (055bb936 SpatialFilter, then TemporalResolve2).
                {
                    let mut vas = VA_RESOLVE_VAS.lock().unwrap_or_else(|e| e.into_inner());
                    if !vas.contains(&v.va) {
                        vas.push(v.va);
                        if vas.len() > 8 {
                            vas.remove(0);
                        }
                    }
                }
                VA_FIRST_DONE.store(false, std::sync::atomic::Ordering::Relaxed);
            }
            break;
        }
        }
    }

    /// Eye/cornea PS watchlist for draw dispatches: log the production
    /// program id whenever a watched eye PS draws, with the current
    /// Resolve cycle. SRV-binding detail for draws is a follow-up
    /// (candidates scan is compute-layout based); the prog ids and
    /// cycle stamps from one Dorm+Diner run settle whether the eye
    /// PS even runs on this path and at which slice id.
    pub(crate) fn va_trace_watch(&self, pso: &pipeline::PipelineState) {
        for (slot, id) in pso.program_ids().iter().enumerate() {
            if VA_WATCH.contains(id) {
                tracing::info!(
                    cycle = VA_CYCLE.load(std::sync::atomic::Ordering::Relaxed),
                    prog = format!("{id:08x}"),
                    slot,
                    "VA_WATCH: eye/cornea PS draw dispatch"
                );
            }
        }
    }

    fn ambient_probe_stage_after(&mut self, pso: &pipeline::PipelineState, stage: ambient::ProbeStage) {
        let Some(vk) = backend::get() else {
            return;
        };
        if let Some(phase) = ambient::probe_log_due(stage) {
            let cands = self.ambient_resolve_2d_candidates(pso);
            let desc: String = cands
                .iter()
                .map(|(k, off, words, v, code, kdxgi)| {
                    format!("{k}@{off}:va={:#x}:{}x{}:c{code}:k{kdxgi}:w3={:08x}", v.va, v.width, v.height, words[3])
                })
                .collect::<Vec<_>>()
                .join(" | ");
            tracing::info!(
                stage = stage.name(),
                phase,
                prog = format!("{:08x}", pso.program_ids()[0]),
                images = desc,
                "AMBIENT_PROBE_STAGE: bindings"
            );
        }
        let Some(slot_cursor) = ambient::probe_stage_step(stage) else {
            return;
        };
        let cands: Vec<_> = self
            .ambient_resolve_2d_candidates(pso)
            .into_iter()
            .filter(|(_, _, _, v, code, kdxgi)| {
                v.width >= 60
                    && v.height >= 40
                    && v.depth == 1
                    && !crate::d3d12x::backend::dxgi_is_depth(*kdxgi)
                    && *code != 0
                    && v.width.saturating_mul(v.height).saturating_mul(12) <= ambient::GRAB_HALF as u32
            })
            .collect();
        if cands.is_empty() {
            return;
        }
        let wanted = stage.slots();
        let mut preferred: Vec<_> = cands.iter().filter(|(_, off, ..)| wanted.contains(off)).collect();
        if stage == ambient::ProbeStage::Evaluate {
            // Diagnostic (run46_r10): dump Evaluate UAV outputs (lb42/44/46).
            // UAV records are buffer V#s and never pass the 2D candidates filter,
            // so resolve them directly: used Uav/Table -> table -> words -> V# VA.
            if let Some(crate::d3d12x::crumbs::Shaders::Compute(program)) = pso.shaders() {
                for res in program
                    .used
                    .iter()
                    .filter(|r| r.kind == ResourceType::Uav && r.root == RootType::Table)
                {
                    let Some(table) = self.ambient_word_table(res.user_data as usize) else {
                        continue;
                    };
                    let Some(words) = self.ambient_words(table, res.table_offset_dwords) else {
                        continue;
                    };
                    let va = u64::from(words[0]) | (u64::from(words[1] & 0xFFFF) << 32);
                    if va == 0 {
                        continue;
                    }
                    let mut prefix = [0u8; 4096];
                    let (nz, first_nz, green_dom, green_two) = if crumbs::peek(va, &mut prefix) {
                        let mut n = 0u32;
                        let mut f = u32::MAX;
                        let mut gd = 0u32;
                        let mut gt = 0u32;
                        for (i, c) in prefix.chunks_exact(4).enumerate() {
                            if c.iter().any(|&b| b != 0) {
                                n += 1;
                                if f == u32::MAX {
                                    f = i as u32;
                                }
                            }
                            // Packed R9G9B9E5 decode (matches r5_analyze unpack).
                            let w = u32::from_le_bytes(c.try_into().unwrap());
                            let e = ((w >> 27) & 0x1F) as i32 - 24;
                            let scale = (e as f32).exp2();
                            let r = (w & 0x1FF) as f32 * scale;
                            let g = ((w >> 9) & 0x1FF) as f32 * scale;
                            let b = ((w >> 18) & 0x1FF) as f32 * scale;
                            if g >= 0.4 && g > 2.0 * r.max(b) {
                                gd += 1;
                            }
                            if (r - 0.0).abs() < 1e-6 && (g - 2.0).abs() < 1e-3 && (b - 0.0).abs() < 1e-6 {
                                gt += 1;
                            }
                        }
                        (n, f, gd, gt)
                    } else {
                        (u32::MAX, u32::MAX, 0, 0)
                    };
                    tracing::info!(
                        off = res.table_offset_dwords,
                        va = format!("{va:#x}"),
                        w1 = format!("{:08x}", words[1]),
                        w2 = format!("{:08x}", words[2]),
                        w3 = format!("{:08x}", words[3]),
                        nz_dwords_4k = nz,
                        first_nz_dword = first_nz,
                        green_dom_4k = green_dom,
                        green_two_4k = green_two,
                        "AMBIENT_PROBE_STAGE: Evaluate UAV record (run46_r10)"
                    );
                }
            }
        }
        if stage == ambient::ProbeStage::Evaluate {
            // Diagnostic (run35_r8): peek CBV dwords +0x138/+0x13c (s52/s53: thickness/step)
            // via the s[16:19] descriptor = compute_user[16..19] (0044 load, root1 off 512).
            {
                static EVAL_CBVS: [std::sync::atomic::AtomicU32; 4] = [const { std::sync::atomic::AtomicU32::new(0) }; 4];
                // Correct path (run38_r8c): used-resources record read, like
                // ambient_views_of_program: Cbv/Table entry -> table via user_data ->
                // record at table_offset_dwords -> words[0..1] = CBV VA.
                let va = {
                    let mut found = 0u64;
                    if let Some(crate::d3d12x::crumbs::Shaders::Compute(program)) = pso.shaders() {
                        for res in program
                            .used
                            .iter()
                            .filter(|r| r.kind == ResourceType::Cbv && r.root == RootType::Table)
                        {
                            let Some(table) = self.ambient_word_table(res.user_data as usize) else {
                                continue;
                            };
                            let Some(words) = self.ambient_words(table, res.table_offset_dwords) else {
                                continue;
                            };
                            let cand =
                                u64::from(words[0]) | (u64::from(words[1] & 0xFFFF) << 32);
                            if cand != 0 {
                                found = cand;
                                break;
                            }
                        }
                    }
                    found
                };
                // Diagnostic (run42_r8d): also dump record words + window +0x100..+0x160.
                {
                    static EVAL_WIN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if va != 0 && EVAL_WIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
                        let mut win = [0u8; 0x60];
                        if crumbs::peek(va + 0x100, &mut win) {
                            let hex: String = win.iter().map(|b| format!("{b:02x}")).collect();
                            tracing::info!(
                                va = format!("{va:#x}"),
                                win100 = hex,
                                "AMBIENT_PROBE_STAGE: Evaluate CBV window +0x100..+0x160"
                            );
                        }
                    }
                }
                // Diagnostic (run125_r48): CBV s14-source window +0x1f0..+0x210
                // (s14 = dword at CBV(s[16:19])+0x1f4, times s24-bfi, @0058/00b4
                // in 86e50f87 march) and alt-CBV +0x380 window (s15 candidate
                // source: s15 = bit-forced dword3 of CBV(s[8:9])+0x380 vec4
                // @003c; alt = second distinct Cbv/Table VA).
                {
                    static EVAL_WIN48: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if va != 0 && EVAL_WIN48.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
                        let mut win = [0u8; 0x20];
                        if crumbs::peek(va + 0x1f0, &mut win) {
                            let hex: String = win.iter().map(|b| format!("{b:02x}")).collect();
                            tracing::info!(
                                va = format!("{va:#x}"),
                                win1f0 = hex,
                                "AMBIENT_PROBE_STAGE: Evaluate CBV window +0x1f0..+0x210 (run125_r48)"
                            );
                        }
                    }
                }
                {
                    static EVAL_WIN48B: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if va != 0 && EVAL_WIN48B.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
                        let mut alt = 0u64;
                        if let Some(crate::d3d12x::crumbs::Shaders::Compute(program)) = pso.shaders() {
                            for res in program
                                .used
                                .iter()
                                .filter(|r| r.kind == ResourceType::Cbv && r.root == RootType::Table)
                            {
                                let Some(table) = self.ambient_word_table(res.user_data as usize) else {
                                    continue;
                                };
                                let Some(words) = self.ambient_words(table, res.table_offset_dwords) else {
                                    continue;
                                };
                                let cand =
                                    u64::from(words[0]) | (u64::from(words[1] & 0xFFFF) << 32);
                                if cand != 0 && cand != va {
                                    alt = cand;
                                    break;
                                }
                            }
                        }
                        if alt != 0 {
                            let mut win = [0u8; 0x10];
                            if crumbs::peek(alt + 0x380, &mut win) {
                                let hex: String = win.iter().map(|b| format!("{b:02x}")).collect();
                                tracing::info!(
                                    alt_va = format!("{alt:#x}"),
                                    alt380 = hex,
                                    "AMBIENT_PROBE_STAGE: Evaluate alt-CBV window +0x380..+0x390 (run125_r48)"
                                );
                            }
                        }
                    }
                }
                // Diagnostic (run45_r9): env-gated force of the two zero dwords.
                if va != 0
                    && std::env::var_os("PENGVIN_AMBIENT_CBV_FORCE").is_some_and(|v| {
                        !v.is_empty() && v != "0"
                    })
                {
                    let (fv52, fv53) = match std::env::var("PENGVIN_AMBIENT_CBV_FORCE_V") {
                        Ok(v) => {
                            let mut it = v.split(',');
                            let a: f32 = it.next().and_then(|s| s.trim().parse().ok()).unwrap_or(1.0);
                            let b: u32 = it.next().and_then(|s| s.trim().parse().ok()).unwrap_or(64);
                            (a, b)
                        }
                        Err(_) => (1.0f32, 64u32),
                    };
                    let c138 = fv52.to_bits().to_le_bytes();
                    let c13c = fv53.to_le_bytes();
                    tracing::info!(s52 = fv52, s53 = fv53, "AMBIENT_PROBE_STAGE: CBV force values (run51_r15)");
                    let mut blk = [0u8; 8];
                    blk[..4].copy_from_slice(&c138);
                    blk[4..].copy_from_slice(&c13c);
                    // crumbs::peek is read-only; write via process memory (same
                    // guarded mapping the title uses). Best-effort, logged once.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            blk.as_ptr(),
                            (va + 0x138) as *mut u8,
                            8,
                        );
                    }
                    // Diagnostic (run80_r17): host readback immediately after force.
                    {
                        let mut rb = [0u8; 8];
                        if crumbs::peek(va + 0x138, &mut rb) {
                            tracing::info!(
                                d138 = format!("{:08x}", u32::from_le_bytes(rb[0..4].try_into().unwrap())),
                                d13c = format!("{:08x}", u32::from_le_bytes(rb[4..8].try_into().unwrap())),
                                "AMBIENT_PROBE_STAGE: Evaluate CBV after force (run80_r17)"
                            );
                        }
                    }
                    static SAID_FORCE: std::sync::Once = std::sync::Once::new();
                    SAID_FORCE.call_once(|| {
                        tracing::info!(
                            va = format!("{va:#x}"),
                            "AMBIENT_PROBE_STAGE: Evaluate CBV forced (s52=1.0 s53=64)"
                        );
                    });
                }
                // Diagnostic (run80_r17): CBV window +0x130..+0x150 (s52/s53/s22 context) x24.
                {
                    static EVAL_WIN17: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if va != 0 && EVAL_WIN17.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24 {
                        let mut win = [0u8; 0x20];
                        if crumbs::peek(va + 0x130, &mut win) {
                            let hex: String = win.iter().map(|b| format!("{b:02x}")).collect();
                            tracing::info!(
                                va = format!("{va:#x}"),
                                win130 = hex,
                                "AMBIENT_PROBE_STAGE: Evaluate CBV window +0x130..+0x150 (run80_r17)"
                            );
                        }
                    }
                }
                // Diagnostic (run93_r26): name 082c gather descriptor (root1 dword 40).
                {
                    static EVAL_GATHER40: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if EVAL_GATHER40.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24 {
                        if let Some(layout) = self.compute_layout.as_deref()
                            && let Some(table) = self.ambient_param_table(layout, 1)
                            && let Some(words) = self.ambient_words(table, 40)
                        {
                            let gva = u64::from(words[0]) | (u64::from(words[1] & 0xFFFF) << 32);
                            tracing::info!(
                                gva = format!("{gva:#x}"),
                                w0 = format!("{:08x}", words[0]),
                                w1 = format!("{:08x}", words[1]),
                                w2 = format!("{:08x}", words[2]),
                                w3 = format!("{:08x}", words[3]),
                                "AMBIENT_PROBE_STAGE: Evaluate gather40 descriptor (run93_r26)"
                            );
                        }
                    }
                }
                // Diagnostic (run52_r16): dump s[44:47] CBV x16 block at +0x160.
                {
                    static EVAL_X16: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if EVAL_X16.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24 {
                        if let Some(crate::d3d12x::crumbs::Shaders::Compute(program)) = pso.shaders() {
                            for res in program
                                .used
                                .iter()
                                .filter(|r| r.root == RootType::Table && r.table_offset_dwords == 120)
                            {
                                let Some(table) = self.ambient_word_table(res.user_data as usize) else {
                                    continue;
                                };
                                let Some(words) = self.ambient_words(table, res.table_offset_dwords) else {
                                    continue;
                                };
                                let bva = u64::from(words[0]) | (u64::from(words[1] & 0xFFFF) << 32);
                                if bva == 0 {
                                    continue;
                                }
                                let mut blk = [0u8; 64];
                                if crumbs::peek(bva + 0x160, &mut blk) {
                                    let rows: Vec<String> = (0..16)
                                        .map(|i| {
                                            format!(
                                                "{:.6}",
                                                f32::from_le_bytes(blk[4 * i..4 * i + 4].try_into().unwrap())
                                            )
                                        })
                                        .collect();
                                    tracing::info!(
                                        bva = format!("{bva:#x}"),
                                        kind = format!("{:?}", res.kind),
                                        x16 = rows.join(","),
                                        "AMBIENT_PROBE_STAGE: Evaluate x16 block peek (run52_r16)"
                                    );
                                }
                            }
                        }
                    }
                }
                // Diagnostic (run83_r18b): probe ring readback (first 32 records).
                if std::env::var_os("PENGVIN_R18B_PROBE").is_some_and(|v| !v.is_empty() && v != "0") {
                    static EVAL_RING: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    // B1 Step-0: peek the ring counter BEFORE consuming a
                    // readback slot - PS records land after the first ambient
                    // hits, so only live peeks (counter != 0) count toward the 4.
                    let mut ring_count = [0u8; 4];
                    let ring_live = crumbs::peek(ambient::R18B_RING_AT as u64, &mut ring_count)
                        && u32::from_le_bytes(ring_count) != 0;
                    if ring_live && EVAL_RING.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
                        let mut ring = vec![0u8; 64 * 32];
                        if crumbs::peek((ambient::R18B_RING_AT + 16) as u64, &mut ring) {
                            for rec in 0..32 {
                                let b = &ring[rec * 64..rec * 64 + 64];
                                let vals: Vec<String> = (0..16).map(|i| format!("{:08x}", u32::from_le_bytes(b[4*i..4*i+4].try_into().unwrap()))).collect();
                                tracing::info!(rec = rec, vals = vals.join(","), "AMBIENT_PROBE_STAGE: R18B probe record (run83_r18b)");
                            }
                        }
                    }
                }
                // Diagnostic (run49_r13): peek the s20/s21 linearization buffer
                // (Srv/Table off24 -> s[20:23] at 008c; pair at buffer+8/+12, 0750).
                {
                    static EVAL_LIN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if EVAL_LIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24 {
                        if let Some(crate::d3d12x::crumbs::Shaders::Compute(program)) = pso.shaders() {
                            for res in program
                                .used
                                .iter()
                                .filter(|r| r.root == RootType::Table && r.table_offset_dwords == 24)
                            {
                                let Some(table) = self.ambient_word_table(res.user_data as usize) else {
                                    continue;
                                };
                                let Some(words) = self.ambient_words(table, res.table_offset_dwords) else {
                                    continue;
                                };
                                let bva = u64::from(words[0]) | (u64::from(words[1] & 0xFFFF) << 32);
                                if bva == 0 {
                                    continue;
                                }
                                let mut blk = [0u8; 0x48];
                                if crumbs::peek(bva, &mut blk) {
                                    let f = |o: usize| f32::from_le_bytes(blk[o..o + 4].try_into().unwrap());
                                    tracing::info!(
                                        bva = format!("{bva:#x}"),
                                        kind = format!("{:?}", res.kind),
                                        at08 = f(0x08),
                                        at0c = f(0x0C),
                                        at10 = f(0x10),
                                        at30 = f(0x30),
                                        at44 = f(0x44),
                                        "AMBIENT_PROBE_STAGE: Evaluate s20/s21 buffer peek (run49_r13)"
                                    );
                                }
                            }
                        }
                    }
                }
                // Diagnostic (run88_r21): CBV window +0x20..+0x30 (s48 block) x24.
                {
                    static EVAL_WIN21: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if va != 0 && EVAL_WIN21.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24 {
                        let mut win = [0u8; 16];
                        if crumbs::peek(va + 0x20, &mut win) {
                            let hex: String = win.iter().map(|b| format!("{b:02x}")).collect();
                            tracing::info!(
                                va = format!("{va:#x}"),
                                win20 = hex,
                                "AMBIENT_PROBE_STAGE: Evaluate CBV window +0x20..+0x30 (run88_r21)"
                            );
                        }
                    }
                }
                // Diagnostic (run50_r14): peek CBV +0x20 (s48 enable) + force under env.
                if va != 0 {
                    let mut w20 = [0u8; 4];
                    if crumbs::peek(va + 0x20, &mut w20) {
                        let d20 = u32::from_le_bytes(w20);
                        static EVAL_S48: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                        if EVAL_S48.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24 {
                            tracing::info!(
                                va = format!("{va:#x}"),
                                d20 = format!("{d20:08x}"),
                                f20 = f32::from_bits(d20),
                                "AMBIENT_PROBE_STAGE: Evaluate s48 peek (run50_r14)"
                            );
                        }
                        if std::env::var_os("PENGVIN_AMBIENT_CBV_FORCE").is_some_and(|v| !v.is_empty() && v != "0") {
                            let one = 1u32.to_le_bytes();
                            unsafe {
                                std::ptr::copy_nonoverlapping(one.as_ptr(), (va + 0x20) as *mut u8, 4);
                            }
                        }
                    }
                }
                let mut raw = [0u8; 12];
                if va != 0 && crumbs::peek(va + 0x138, &mut raw) {
                    let d0 = u32::from_le_bytes(raw[0..4].try_into().unwrap());
                    let d1 = u32::from_le_bytes(raw[4..8].try_into().unwrap());
                    let d2 = u32::from_le_bytes(raw[8..12].try_into().unwrap());
                    let f0 = f32::from_bits(d0);
                    let f1 = f32::from_bits(d1);
                    let f2 = f32::from_bits(d2);
                    let n = EVAL_CBVS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if n < 24 {
                        tracing::info!(
                            va = format!("{va:#x}"),
                            d138 = format!("{d0:08x}"),
                            f138 = f0,
                            d13c = format!("{d1:08x}"),
                            f13c = f1,
                            d144 = format!("{d2:08x}"),
                            f144 = f2,
                            "AMBIENT_PROBE_STAGE: Evaluate CBV peek (v19 thickness inputs)"
                        );
                    }
                }
            }
            // Diagnostic (run31_r6): also grab p0@416 (1536x1748, bound in the same dispatch)
            // so the s[52:55] sampler/addressing question for the 0x120 gather is dump-answerable.
            static SAID_EVAL_USER: std::sync::Once = std::sync::Once::new();
            SAID_EVAL_USER.call_once(|| {
                let user_hex: String = self
                    .compute_user
                    .iter()
                    .take(24)
                    .enumerate()
                    .map(|(i, w)| format!("u{i}={w:08x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                tracing::info!(user = user_hex, "AMBIENT_PROBE_STAGE: Evaluate compute_user");
            });
            for cand in cands.iter() {
                if cand.0 == "p0" && cand.1 == 416 && !preferred.iter().any(|(_, o, ..)| *o == 416) {
                    preferred.push(cand);
                }
            }
        }
        let (_, off, words, view, code, kdxgi) = if !preferred.is_empty() {
            preferred[slot_cursor % preferred.len()]
        } else {
            &cands[slot_cursor % cands.len()]
        };
        let packed = *code == 20;
        let grab_role = if packed { Role::Resolve } else { Role::Radiance };
        let args = Args {
            sharp: *words,
            width: view.width,
            height: view.height,
            depth: 1,
            cells: ambient::CELLS_AT as u64,
            out: ambient::GRAB_AT as u64,
            cap: 0.0,
            follow: ambient::FOLLOW,
            level: 0.0,
            most: 0.0,
            points: ambient::POINTS_AT as u64,
            depth_at: 0,
            depth_sharp: [0; 8],
        };
        self.quiesce();
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT | backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
        );
        let groups = ambient::groups(grab_role, view);
        if self.ambient_run(vk, Pass::Grab, grab_role, &args, groups) {
            tracing::info!(
                stage = stage.name(),
                off,
                va = format!("{:#x}", view.va),
                w = view.width,
                h = view.height,
                code,
                kdxgi,
                packed,
                "AMBIENT_PROBE_STAGE: grabbing image"
            );
            ambient::resolve_srv_grabbed(stage.name(), *off, view.va, view, packed);
        }
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            backend::VK_ACCESS_2_MEMORY_READ_BIT | backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
        );
        self.compute_clobbered();
    }

    /// The descriptor table root parameter `param` of the compute layout names, if the title set it.
    fn ambient_param_table(&self, layout: &RootLayout, param: usize) -> Option<u64> {
        if !param_set(self.compute.given, param) {
            return None;
        }
        let slot = layout.params.get(param)?;
        let at = match slot.location {
            RootLocation::UserSgpr(at) => at as usize,
            RootLocation::Spill(at) => spill_start(false) + at as usize,
        };
        self.ambient_word_table(at)
    }

    /// The descriptor table the user-data word `at` names: the address of its first descriptor.
    fn ambient_word_table(&self, at: usize) -> Option<u64> {
        let table = u64::from(*self.compute_user.get(at)?);
        (table != 0).then_some(table)
    }

    /// The 8 words of the record at `offset` dwords into the table, as the title keeps them.
    fn ambient_words(&self, table: u64, offset: u32) -> Option<[u32; 8]> {
        let mut raw = [0u8; 32];
        if !crumbs::peek(table + u64::from(offset) * 4, &mut raw) {
            return None;
        }
        Some(std::array::from_fn(|i| u32::from_le_bytes(raw[4 * i..4 * i + 4].try_into().unwrap())))
    }

    /// The records in the first 32 slots of one of the title's descriptor tables that name a
    /// texture, as text: an entry is `<slot>=<address of the texture>`.
    fn ambient_table_report(&self, table: u64) -> String {
        (0..32u32)
            .filter_map(|slot| {
                let words = self.ambient_words(table, slot * 8)?;
                (words[3] >> 28 >= 8).then_some(format!("{slot}={:#x}", u64::from(words[0]) << 8))
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}
