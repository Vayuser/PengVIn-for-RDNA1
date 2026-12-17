use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use pengvin_core::bench_stats::{Segment, ShaderObjectCache, Summary, segment_stats};
use pengvin_core::hud::Level;
use pengvin_gpu::hud::{
    Results, ResultsExport, ResultsExportState, ResultsHandle, ResultsSettings, ResultsVerdict,
    SystemInfo,
};
use pengvin_loader::frame_rate;
use pengvin_loader::script_hook::{BenchmarkResults, BenchmarkResultsHooks};
use pengvin_loader::settings::SessionRunState;

use crate::benchmark::provenance::MenuGraphics;
use crate::benchmark::{CacheState, Provenance, Verdict, measured_hud_levels, shader_object_cache_label};

#[derive(serde::Deserialize)]
struct ResultsSession {
    system: Provenance,
    runs: Vec<ResultsRun>,
}

#[derive(serde::Deserialize)]
struct ResultsRun {
    run_id: String,
    state: SessionRunState,
    path: Option<PathBuf>,
    provisional_verdict: Option<Verdict>,
    final_verdict: Option<Verdict>,
    shader_object_cache: Option<ShaderObjectCache>,
}

impl ResultsSession {
    fn read() -> Option<Self> {
        let path = pengvin_loader::settings::settings()
            .benchmark_session
            .as_deref()?;
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    fn take_run(&mut self, run_id: &str) -> Option<ResultsRun> {
        let index = self.runs.iter().position(|run| run.run_id == run_id)?;
        Some(self.runs.swap_remove(index))
    }
}

struct ShownBenchmark {
    run_id: String,
    handle: ResultsHandle,
    summary: Option<Summary>,
    hud_level: Option<Level>,
    graphics: MenuGraphics,
    next_read: Instant,
}

struct BenchmarkReports {
    shown: Option<ShownBenchmark>,
    previous: BTreeMap<Level, (MenuGraphics, Summary)>,
}

static BENCHMARK_REPORTS: Mutex<BenchmarkReports> = Mutex::new(BenchmarkReports {
    shown: None,
    previous: BTreeMap::new(),
});

impl BenchmarkReports {
    fn comparable(&self, hud_level: Option<Level>, graphics: &MenuGraphics) -> Option<Summary> {
        let (prior, summary) = self.previous.get(&hud_level?)?;
        (graphics == prior).then(|| summary.clone())
    }
}

fn stable_hud_level(changes: &[(u64, Level)], start: u64, end: u64) -> Option<Level> {
    let levels = measured_hud_levels(changes, start, end);
    match levels.as_slice() {
        [level] => Some(level.level),
        _ => None,
    }
}

/// The level the HUD held through the measured window, from the history frozen with the run.
fn results_hud_level(results: &BenchmarkResults) -> Option<Level> {
    let window = results.windows.iter().find(|window| window.segment == Segment::Measured)?;
    stable_hud_level(&results.hud_changes, window.start_ns, window.end_ns)
}

const EXPORT_POLL_INTERVAL: Duration = Duration::from_millis(250);

fn hud_verdict(verdict: Verdict) -> (ResultsVerdict, Vec<String>) {
    let (verdict, reasons) = match verdict {
        Verdict::Yes => (ResultsVerdict::Yes, Vec::new()),
        Verdict::No { reasons } if reasons.as_slice() == [crate::benchmark::Reason::Uncertified] => {
            return (ResultsVerdict::No, vec!["Route check only. Run again for a score.".into()]);
        }
        Verdict::No { reasons } => (ResultsVerdict::No, reasons),
    };
    let reasons = reasons.into_iter().map(|reason| reason.label().to_owned()).collect();
    (verdict, reasons)
}

fn provisional_verdict(verdict: Option<Verdict>) -> (ResultsVerdict, Vec<String>) {
    verdict.map_or_else(|| (ResultsVerdict::Pending, Vec::new()), hud_verdict)
}

fn show_benchmark_results(results: BenchmarkResults) {
    let mut system = SystemInfo::default();
    let mut settings = ResultsSettings::default();
    let mut verdict = ResultsVerdict::Pending;
    let mut reasons = Vec::new();
    if let Some(mut session) = ResultsSession::read() {
        let shader_object_cache = session.take_run(&results.run_id).and_then(|run| {
            (verdict, reasons) = provisional_verdict(run.provisional_verdict);
            run.shader_object_cache.as_ref().map(shader_object_cache_label)
        });
        let source = session.system;
        system = SystemInfo {
            cpu: source.cpu,
            gpu: source.gpu,
            driver: source.driver,
            kernel: source.kernel_release,
        };
        settings = ResultsSettings {
            render_extent: source.render_extent_px,
            output_extent: source.output_extent_px,
            upscaler: source.upscaler,
            frame_generation: source.frame_generation,
            shader_object_cache,
            cache: source.cache.map(|state| match state {
                CacheState::Cold => "Cold".into(),
                CacheState::Warm => "Warm".into(),
            }),
        };
    }
    let mut reports = BENCHMARK_REPORTS.lock().unwrap_or_else(|e| e.into_inner());
    let summary = segment_stats(&results.samples, Segment::Measured).map(|stats| stats.summary);
    let hud_level = results_hud_level(&results);
    let graphics = MenuGraphics::current();
    let handle = pengvin_gpu::hud::show_benchmark_results(
        Results {
            origin: results.origin,
            samples: results.samples,
            windows: results.windows,
            previous: reports.comparable(hud_level, &graphics),
            verdict,
            reasons,
            system,
            settings,
            timestamp: None,
            file_name: None,
        },
        |_| {},
    );
    reports.shown = Some(ShownBenchmark {
        run_id: results.run_id,
        handle,
        summary,
        hud_level,
        graphics,
        next_read: Instant::now() + EXPORT_POLL_INTERVAL,
    });
}

fn poll_benchmark_results_export() {
    let mut reports = BENCHMARK_REPORTS.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let Some(shown) = reports
        .shown
        .as_mut()
        .filter(|shown| now >= shown.next_read)
    else {
        return;
    };
    shown.next_read = now + EXPORT_POLL_INTERVAL;
    if let Some(run) =
        ResultsSession::read().and_then(|mut session| session.take_run(&shown.run_id))
        && matches!(run.state, SessionRunState::Saving)
    {
        let (verdict, reasons) = provisional_verdict(run.provisional_verdict);
        pengvin_gpu::hud::update_benchmark_results_export(
            shown.handle,
            ResultsExport {
                state: ResultsExportState::Saving,
                path: None,
                verdict,
                reasons,
            },
        );
    }
}

fn completed_export(run: Option<ResultsRun>) -> ResultsExport {
    if let Some(run) = run
        && matches!(run.state, SessionRunState::Saved)
        && let (Some(path), Some(verdict)) = (run.path, run.final_verdict)
    {
        let (verdict, reasons) = hud_verdict(verdict);
        ResultsExport {
            state: ResultsExportState::Saved,
            path: Some(path),
            verdict,
            reasons,
        }
    } else {
        ResultsExport {
            state: ResultsExportState::Failed,
            path: None,
            verdict: ResultsVerdict::No,
            reasons: Vec::new(),
        }
    }
}

fn update_benchmark_results_export(run_id: &str, acknowledgement: pengvin_loader::script_hook::BenchmarkExportAck) {
    let mut reports = BENCHMARK_REPORTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(shown) = reports.shown.take_if(|shown| shown.run_id == run_id) else {
        return;
    };
    use pengvin_loader::script_hook::BenchmarkExportAck;

    let run = (acknowledgement == BenchmarkExportAck::Saved)
        .then(ResultsSession::read)
        .flatten()
        .and_then(|mut session| session.take_run(run_id));
    let export = if acknowledgement == BenchmarkExportAck::Unconfirmed {
        ResultsExport {
            state: ResultsExportState::Unconfirmed,
            path: None,
            verdict: ResultsVerdict::No,
            reasons: Vec::new(),
        }
    } else {
        completed_export(run)
    };
    if export.verdict == ResultsVerdict::Yes
        && let (Some(level), Some(summary)) = (shown.hud_level, shown.summary)
    {
        reports.previous.insert(level, (shown.graphics, summary));
    }
    pengvin_gpu::hud::update_benchmark_results_export(shown.handle, export);
}

pub enum Mode {
    Bind { imports: bool },
    Execute { auto_pager: bool, play: bool },
}

fn check_cpu_features_with(has_avx2: bool) -> Result<()> {
    if has_avx2 {
        return Ok(());
    }
    anyhow::bail!("this CPU does not support AVX2, which Xbox Series titles require");
}

fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    check_cpu_features_with(has_avx2)
}

fn fsr4_asked() -> Option<pengvin_loader::resolution::Fsr4Preset> {
    let preset = pengvin_loader::resolution::Fsr4Preset::asked()?;
    let settings = crate::settings::get();
    pengvin_hle::modules::fidelityfx::set_prefer_fsr3(
        settings.display.upscaler == pengvin_loader::resolution::Upscaler::Fsr3,
    );
    let dir = settings.paths.fsr4();
    match pengvin_hle::modules::fidelityfx::ask(&dir) {
        Ok(what) => {
            println!("fsr4: {what}");
            Some(preset)
        }
        Err(why) => {
            println!("fsr4: {why}: the title's own upscaler runs");
            None
        }
    }
}

/// The display the benchmark reports: the output the patches applied (the title's own default when
/// they refused), its render extent and the upscaler that is really in place.
struct DisplayReport {
    output: [u32; 2],
    render: [u32; 2],
    upscaler: String,
}

fn display_report(
    applied_output: Option<(u32, u32)>,
    fsr4: Option<(pengvin_loader::resolution::Fsr4Preset, bool)>,
    settings: &crate::settings::Settings,
) -> DisplayReport {
    let output = applied_output.unwrap_or_else(pengvin_loader::resolution::default_output);
    // Only a FidelityFX patch that applied sets the render size and names the upscaler.
    let applied = fsr4.and_then(|(preset, applied)| applied.then_some(preset));
    let (render, upscaler) = crate::benchmark::provenance::rendered(settings, output, applied);
    DisplayReport {
        output: [output.0, output.1],
        render,
        upscaler,
    }
}

static DEPTH_OF_FIELD_DISABLED: std::sync::OnceLock<()> = std::sync::OnceLock::new();

pub fn depth_of_field_active() -> bool {
    DEPTH_OF_FIELD_DISABLED.get().is_none()
}

fn finish_play() {
    pengvin_gpu::light::flush();
    crate::pengvin_menu::config::flush_hud_press();
    let generated = pengvin_gpu::vk::dlssg::generated_frames();
    if generated > 0 || crate::settings::get().display.xefg || crate::settings::get().display.dlss_frame_generation != pengvin_gpu::vk::dlssg::Mode::Off {
        tracing::info!(generated, "Frame generation: generated frames accepted for presentation");
        crate::run::channel::play_frame_generation(generated > 0);
    }
}

pub fn run(exe: &Path, mode: Mode) -> Result<()> {
    use pengvin_hle::{HleResolver, HostPolicy};

    let (execute, imports) = match mode {
        Mode::Bind { imports } => (false, imports),
        Mode::Execute { .. } => (true, false),
    };

    // A pool view's hole is allocated in the title's cgroup while dumped, and the OOM cuts the core.
    if !crate::settings::get().dev.dump_shared
        && let Err(why) = pengvin_linux::crash::leave_shared_memory_out_of_cores()
    {
        tracing::warn!("core dumps keep shared memory: {why}");
    }
    if execute {
        check_cpu_features()?;
        pengvin_linux::wait::supported().map_err(anyhow::Error::msg)?;
        // Must run before any thread starts: `unshare(CLONE_NEWUSER | CLONE_NEWNET)` needs a single thread.
        pengvin_linux::net::isolate_loopback_only().map_err(anyhow::Error::msg)?;
        // Timer slack and nice are set before any thread spawns so every thread inherits them.
        pengvin_hle::runtime::use_console_timers();
    }
    let saves = crate::settings::get().paths.saves.to_path_buf();
    let data_subdir = |sub: String| -> Result<std::path::PathBuf> {
        let dir = saves.join(sub);
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        Ok(dir)
    };
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let hash = blake3::hash(&original).to_hex();
    drop(original);
    match pengvin_game::identify(&hash) {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    let title = pengvin_hle::runtime::Title::from_dir(title_dir);
    let storage = data_subdir(format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    pengvin_hle::modules::files::mount_at('G', title_dir);
    let temp = data_subdir(format!("{:08X}/temp", title.id))?;
    pengvin_hle::modules::files::mount_at('T', &temp);
    if execute {
        pengvin_loader::log_crashes_to(temp.with_file_name("crashes.log"))
            .map_err(anyhow::Error::msg)?;
        pengvin_win32::psm::hold_instance(&temp.with_file_name("instance.lock"))
            .map_err(anyhow::Error::msg)?;
        pengvin_win32::psm::after_suspend(finish_play);
        pengvin_win32::psm::end_on_signals().map_err(anyhow::Error::msg)?;
    }
    if execute && let Some(set) = &crate::settings::get().dev.title_set {
        let shadow = crate::settings::get().paths.cache.join(format!("{:08X}/title-set", title.id));
        pengvin_hle::modules::title_set::setup(set, &storage, &shadow);
    }
    pengvin_hle::runtime::set_title(pengvin_hle::runtime::Title { storage, ..title });
    if execute && let Some(path) = &crate::settings::get().dev.audio_capture {
        pengvin_hle::modules::audio::capture::start(path.to_path_buf());
    }
    println!("console        {}", pengvin_hle::console::current().name());

    let settings = crate::settings::get();
    let display = &settings.display;
    let xess = execute && display.upscaler == pengvin_loader::resolution::Upscaler::Xess;
    let shared = execute && settings.live_upscaling()
        && settings.paths.fsr4().join(pengvin_hle::modules::fidelityfx::DLL).is_file();
    if shared {
        pengvin_hle::modules::fidelityfx::enable_switching(
            display.selected_upscaler(), display.upscaler_quality,
            pengvin_gpu::external::dlss::Files::in_folder(&settings.paths.dlss()),
            settings.verified_xess().then(|| settings.paths.xess()),
        ).map_err(anyhow::Error::msg)?;
    }
    let fsr4 = if xess && !shared {
        pengvin_hle::modules::fidelityfx::xess::ask(&settings.paths.xess(), &settings.paths.fsr4(), display.upscaler_quality)
            .map_err(anyhow::Error::msg)?;
        Some(display.upscaler_quality)
    } else if execute {
        fsr4_asked()
    } else {
        None
    };
    if execute && crate::pengvin_menu::enabled() {
        crate::pengvin_menu::prepare_boot_output(&saves);
    }
    if execute {
        if pengvin_hle::modules::bvh_builder::enable_if_supported() {
            println!("ray tracing    host acceleration structures (XboxBvhBuilder.dll replaced)");
        } else {
            println!("ray tracing    the console's BVH, built by the title's XboxBvhBuilder.dll");
        }
    }
    let resolver = HleResolver::new(HostPolicy::none());
    let host = HostPolicy::default();
    let wanted = |dll: &str| {
        host.allows(dll) || !pengvin_hle::registry().iter().any(|m| m.serves(dll))
    };
    // SAFETY: nothing else maps at the images' ranges; they stay mapped for the process.
    let title = unsafe { pengvin_loader::map_native_title(exe, &wanted)? };
    crate::run::channel::benchmark_title_loaded(&title.main.info)?;
    let base = title.main.image_base as usize;
    pengvin_hle::runtime::set_main_image(base);
    pengvin_hle::runtime::set_image_path(base, exe);
    println!(
        "mapped at      {base:#x} (preferred {:#x})",
        title.main.info.image_base
    );
    pengvin_loader::keyboard_events::start(base);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    for dll in &title.dlls {
        println!("title dll      {} at {:#x}", dll.name, dll.image_base as usize);
        pengvin_hle::runtime::set_image_path(dll.image_base as usize, &title_dir.join(&dll.name));
    }
    let with_dlls = pengvin_loader::NativeTitleDlls {
        inner: &resolver,
        dlls: &title.dlls,
    };
    let with_dlls = pengvin_hle::modules::bink::SkipMovies { inner: &with_dlls };
    let reports = title.bind(&with_dlls)?;
    let mut missing: Vec<&str> = Vec::new();
    for (name, bound) in &reports {
        println!(
            "bound          {name}: {} hle/title, {} win32, {} missing",
            bound.hle,
            bound.win32,
            bound.missing.len()
        );
        for m in &bound.missing {
            println!("  missing      {m}");
            missing.push(m);
        }
        if imports {
            for (import, by) in &bound.bound {
                println!("  import       {name}\t{import}\t{by}");
            }
        }
    }
    let imported: Vec<&str> = title.main.info.imports.iter().map(|m| m.dll.as_str()).collect();
    let mapped: Vec<&str> = title.dlls.iter().map(|d| d.name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &missing);
    if !absent.is_empty() {
        let message = format!(
            "{} not in {}, and PengVIn does not provide {}: the package is incomplete; copy \
             every file of the package next to the executable",
            absent.join(", "),
            title_dir.display(),
            if absent.len() == 1 { "it" } else { "them" },
        );
        println!("missing dlls   {message}");
        if execute {
            anyhow::bail!("the title's own DLLs are missing: {message}");
        }
    }
    // SAFETY: bound above; no title code has run.
    unsafe { title.finish()? };
    // SAFETY: the title, mapped, its TLS set up by `finish`.
    unsafe { pengvin_loader::remember_title_tls(base, &title.main.info) };
    let late_dir = title_dir.to_path_buf();
    pengvin_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        let host = HostPolicy::default();
        let wanted = |dll: &str| {
            host.allows(dll) || !pengvin_hle::registry().iter().any(|m| m.serves(dll))
        };
        if !wanted(file) {
            return Ok(None);
        }
        let resolver = HleResolver::new(HostPolicy::none());
        let chain = pengvin_hle::modules::bink::SkipMovies { inner: &resolver };
        // SAFETY: the title calls `LoadLibrary` on a thread with a TEB, after `finish`.
        let loaded = unsafe { pengvin_loader::load_late(file, &late_dir, &wanted, &chain) }
            .map_err(|e| format!("{e:#}"))?;
        Ok(loaded.map(|(base, new)| {
            for dll in new {
                println!("title dll      {} at {:#x} (loaded by the title)", dll.name, dll.base);
                println!(
                    "bound          {}: {} hle/title, {} win32, {} missing",
                    dll.name,
                    dll.bound.hle,
                    dll.bound.win32,
                    dll.bound.missing.len()
                );
                for m in &dll.bound.missing {
                    println!("  missing      {m}");
                }
                pengvin_hle::runtime::set_image_path(dll.base, &late_dir.join(&dll.name));
            }
            base
        }))
    }));
    let (tls_images, callbacks) = pengvin_loader::tls_summary();
    println!("tls            {tls_images} images with static TLS, {callbacks} TLS callbacks");
    if !execute {
        return Ok(());
    }
    let size = title.main.info.size_of_image as usize;
    let mut mips_hooks = None;
    let mut vignette = None;
    let mut heat_haze = None;
    let mut depth_of_field = None;
    let mut slot2_hooks = None;
    let mut frame_trace = None;
    let mut render_phases_hook = None;
    let gate_hooks = if hash.eq_ignore_ascii_case(pengvin_game::RETAIL_BLAKE3) {
        let mapped = Mapped { base, size };
        let hooks = pengvin_game::hooks::for_build(&hash, &mapped)
            .map_err(|refused| anyhow::anyhow!("the hook table does not fit the mapped image: {refused}"))?;
        mips_hooks = hooks.mips.as_ref();
        vignette = hooks.vignette;
        heat_haze = hooks.heat_haze;
        depth_of_field = hooks.depth_of_field;
        slot2_hooks = hooks.slot2.as_ref();
        frame_trace = hooks.frame_trace;
        render_phases_hook = hooks.render_phases;
        Some((
            hooks
                .gate_store
                .ok_or_else(|| anyhow::anyhow!("the hook table of this build holds no gate store"))?,
            hooks
                .bvh
                .ok_or_else(|| anyhow::anyhow!("the hook table of this build holds no structure arena"))?,
        ))
    } else {
        None
    };
    // Recording threads 5-8 (#1630 N23g): relocate static per-thread tables and place
    // setter replay detours after TLS is remembered and hook tables are checked, before
    // any other title-code patch or detour.
    // SAFETY: the title image is mapped, TLS is set up, and no title thread runs yet.
    unsafe { pengvin_loader::recording_threads::apply_asked(&hash, base) }.map_err(anyhow::Error::msg)?;
    let dev = &crate::settings::get().dev;
    if dev.shadow_batch {
        pengvin_gpu::d3d12x::enable_shadow_batch();
    }
    if dev.lighting_first {
        unsafe { pengvin_loader::recording_threads::lighting::install(base, size, &hash) }?;
    }
    let auto_pager = matches!(mode, Mode::Execute { auto_pager: true, .. });
    if dev.nv05 && (gate_hooks.is_some() || (dev.pager_vram && !auto_pager)) {
        let mapped = Mapped { base, size };
        let switches = crate::stream_pager::ledger::Switches::of(dev);
        // SAFETY: the retail image is mapped and no title thread has started.
        // Any refusal exits this launch before title code can see the image.
        unsafe { crate::stream_pager::startup::install(&hash, &mapped, base, switches, auto_pager) }?;
    }
    if crate::settings::get().dev.rico.key_prompts {
        if hash.eq_ignore_ascii_case(pengvin_game::RETAIL_BLAKE3) {
            // SAFETY: the original executable is the retail build these offsets were checked
            // on; the image is bound and no title thread runs yet.
            match unsafe {
                pengvin_game::prompts::hook::install(
                    &pengvin_loader::rico_image(base, &title.main.info),
                    pengvin_game::RETAIL_KEY_PROMPTS,
                )
            } {
                Ok(()) => println!("prompts        RICO key caps: hook placed"),
                Err(refused) => println!("prompts        controller pictures: {refused}"),
            }
        } else {
            println!("prompts        controller pictures: RICO's key caps need the retail build");
        }
    }
    pengvin_hle::require_unified_memory();
    match mips_hooks {
        // SAFETY: the supported image is mapped, `for_build` found the table's bytes in it
        // (after `finish`'s and the prompts hook's writes, which touch none of them), and no
        // title thread has run yet.
        Some(m) => match unsafe { crate::mips::install(base, m) } {
            Ok(sites) => println!("streamed       the mips group placed: {sites} sites"),
            Err(crate::mips::NotPlaced::Refused(why)) => {
                println!("streamed       the mips group is not placed: {why}")
            }
            Err(crate::mips::NotPlaced::LeftIn(why)) => {
                anyhow::bail!("the mips group is left in part in the title's code: {why}")
            }
        },
        None => println!("streamed       the mips group is not placed: the hook table of this build holds none (the retail build has it)"),
    }
    let interval = frame_rate::asked_interval_ms();
    let rate = interval.map(frame_rate::title_rate);
    let done = unsafe { frame_rate::apply(base, size, rate, &frame_rate::SITES) };
    if let (Some(ms), Some(rate)) = (interval, rate) {
        let patched = done
            .iter()
            .filter(|d| **d == frame_rate::Patched::Done)
            .count();
        println!(
            "frame rate: our clock {ms} ms; the title's rate {rate} ({patched} of {} reads of its setting patched; it asks for {} us at 60 Hz)",
            done.len(),
            frame_rate::title_interval_us(rate, false)
        );
    }
    if hash.eq_ignore_ascii_case(pengvin_game::RETAIL_BLAKE3) {
        // SAFETY: the supported image is mapped and its entry point has not run.
        unsafe { pengvin_loader::pad_effects::install_asked(base, size) };
        unsafe { pengvin_loader::haptics::install_asked(base, size) };
        // SAFETY: as above.
        if let Err(left) = unsafe { pengvin_loader::first_person::apply_asked(base, size) } {
            anyhow::bail!("first person: a failed write left the title's code patched or writable: {left}");
        }
    }
    let output = crate::pengvin_menu::boot_state()
        .filter(|state| state.sized)
        .map(|state| (state.rx, state.ry))
        .or_else(pengvin_loader::resolution::asked_output);
    let ultrawide = if crate::pengvin_menu::enabled() {
        crate::pengvin_menu::apply_boot_ultrawide(base, fsr4.is_some())
    } else if execute && hash.eq_ignore_ascii_case(pengvin_game::RETAIL_BLAKE3)
        && let Some((w, h)) = output.filter(|&size| pengvin_loader::resolution::three_by_two(size))
    {
        let native = fsr4.is_none_or(|preset| preset == pengvin_loader::resolution::Fsr4Preset::NativeAA);
        pengvin_loader::ultrawide::apply_boot_patches(base, w, h, None, 1.0, native, fsr4.is_some())
    } else {
        false
    };
    let applied_output = if ultrawide {
        output
    } else {
        unsafe { pengvin_loader::resolution::apply_asked(base, size, output) }
    };
    unsafe { pengvin_loader::resolution::apply_even_render_size(base, size, output) };
    let fsr4_applied = fsr4
        .is_some_and(|preset| unsafe { pengvin_loader::resolution::apply_upscaler(base, size, preset, display.selected_upscaler(), shared) });
    if xess && !fsr4_applied {
        anyhow::bail!("XeSS: could not enable the title upscaler interface");
    }
    if crate::pengvin_menu::enabled() {
        crate::pengvin_menu::install(base, &saves);
    }
    unsafe { pengvin_loader::watchdog::apply_asked(base, size) };
    unsafe { pengvin_loader::weather::apply(base, size) };
    // SAFETY: the image stays mapped for the process.
    unsafe {
        pengvin_loader::script_heap::explain_faults(
            base,
            size,
            pengvin_gpu::um::tell_now,
            pengvin_gpu::title_memory_off_limits,
        );
        pengvin_loader::model_lists::explain_faults(
            base,
            size,
            pengvin_gpu::um::tell_now,
            pengvin_hle::modules::title_memory,
            pengvin_gpu::title_memory_off_limits,
        );
        pengvin_loader::vehicle_pool::watch(base, size, pengvin_gpu::title_memory_off_limits);
    }
    if pengvin_loader::settings::settings()
        .benchmark_session
        .is_some()
    {
        pengvin_loader::script_hook::install_benchmark_results_hooks(BenchmarkResultsHooks {
            show: show_benchmark_results,
            poll_export: poll_benchmark_results_export,
            update_export: update_benchmark_results_export,
            input: pengvin_gpu::hud::results_input,
            visible: pengvin_gpu::hud::benchmark_results_visible,
            before_exit: crate::run::channel::await_benchmark_exports,
        })
        .map_err(|_installed| anyhow::anyhow!("benchmark results hooks already installed"))?;
    }
    unsafe {
        pengvin_loader::script_hook::install_asked(base, &title.main.info, pengvin_gpu::presents)
    };
    let display = display_report(
        applied_output,
        fsr4.map(|preset| (preset, fsr4_applied)),
        crate::settings::get(),
    );
    let output = (display.output[0], display.output[1]);
    let menu_scale = crate::pengvin_menu::enabled()
        .then(crate::pengvin_menu::boot_render_scale)
        .flatten();
    let asked_scale = crate::settings::get().display.render_scale.map(|s| s.get());
    // A preset that did not apply leaves the title's own upscaler in charge of the render size.
    let active_fsr4 = fsr4.filter(|_| fsr4_applied);
    let render = if shared && fsr4_applied {
        Some(output)
    } else {
        boot_render_size(output, active_fsr4, menu_scale, asked_scale)
    };
    // Frame generation rides on the FSR 4 patch: a requested preset that did not apply never
    // generates frames, whatever the settings and the DLL say.
    let frame_generation =
        fsr4_applied && crate::benchmark::provenance::frame_generation(crate::settings::get());
    crate::run::channel::benchmark_display(
        display.output,
        display.render,
        display.upscaler,
        frame_generation,
    );
    // SAFETY: the image stays mapped and nothing of it has run yet.
    if !ultrawide {
        unsafe { pengvin_loader::pool_sizes::apply(base, size, render) };
    }
    pengvin_gpu::set_table_drain(
        pengvin_loader::table_copies::drain_now,
        pengvin_loader::table_copies::issued,
    );
    pengvin_gpu::set_pool_table_scan(pengvin_loader::table_copies::scan_pool_writes);
    pengvin_gpu::start_slot_map();
    pengvin_loader::table_copies::set_worker_pin(pengvin_gpu::topology::pin_background_worker);
    let tables_seen = unsafe {
        pengvin_loader::table_copies::watch(
            base,
            size,
            pengvin_gpu::table_copies_compact,
            pengvin_gpu::begin_table_drain,
        )
    };
    let frees_seen = unsafe { pengvin_loader::title_frees::watch(base, size, pengvin_gpu::title_freed) };
    unsafe { pengvin_loader::fence_polls::install(base, size, pengvin_gpu::title_fence_polled) };
    pengvin_gpu::slot_sources_seen(frees_seen, tables_seen);
    match gate_hooks {
        Some((gates, arena)) => {
            let code = |f: pengvin_game::hooks::Function| pengvin_loader::gate_store::Code {
                rva: f.rva,
                bytes: f.entry,
                rip_relative: f.rip_relative,
            };
            // SAFETY: the supported image is mapped and no title code has run; `for_build`
            // found the table's bytes in it before any patcher touched the image.
            let placed = unsafe {
                pengvin_loader::gate_store::install(
                    base,
                    size,
                    code(gates.store),
                    code(gates.init),
                    gates.pointer,
                    gates.counter,
                    pengvin_gpu::title_stored,
                )
            };
            if !placed {
                anyhow::bail!("the title's stores to its memory-gate word could not be hooked");
            }
            // SAFETY: as above: `for_build` found the table's bytes in the mapped image, and no
            // title thread runs yet.
            unsafe { crate::arena::place(base, &arena) }
                .map_err(|refused| anyhow::anyhow!("the title's structure arena could not be hooked: {refused}"))?;
        }
        None => tracing::warn!(
            %hash,
            "this build is not the retail one: the title's own stores to its memory-gate word are not hooked and nothing else watches them, so a wait on memory that only the title's CPU releases can stand forever"
        ),
    }
    // SAFETY: `for_build` found the table's bytes in the mapped image, and no title thread runs yet.
    match frame_trace.map(|trace| unsafe { crate::frame_trace::place(base, &trace) }) {
        Some(Ok(())) => println!("frames         the title's frame beginnings are paced at its pace wait"),
        Some(Err(refused)) => println!("frames         the title's pace wait is not hooked, its presents are paced: {refused}"),
        None => println!("frames         its presents are paced: pacing the title's frame beginnings needs the retail build"),
    }
    let display = &crate::settings::get().display;
    crate::vignette::set(display.vignette);
    match vignette.map(|hook| unsafe { crate::vignette::place(base, hook) }) {
        Some(Ok(())) if !display.vignette => println!("vignette       off"),
        Some(Ok(())) => {}
        Some(Err(refused)) => println!("vignette       stays on: {refused}"),
        None => println!("vignette       stays on: turning it off needs the retail build"),
    }
    // SAFETY: the retail hook table was checked above, before starting title threads.
    match heat_haze.map(|hook| unsafe { crate::heat_haze::place(base, hook) }) {
        Some(Ok(())) => {
            crate::heat_haze::set(display.heat_haze);
            if !display.heat_haze {
                println!("heat haze      off");
            }
        }
        Some(Err(refused)) => println!("heat haze      toggle unavailable: {refused}"),
        None => println!("heat haze      toggle needs the retail build"),
    }
    if !display.depth_of_field {
        const NO_STORE: [u8; 6] = [0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00];
        let left_out = depth_of_field.map(|hook| unsafe {
            pengvin_loader::detour::patch(base + hook.mode_store, hook.mode_store_code, &NO_STORE)
        });
        match left_out {
            Some(Ok(())) => {
                let _ = DEPTH_OF_FIELD_DISABLED.set(());
                println!("depth of field off");
            }
            Some(Err(refused)) => println!("depth of field stays on: {refused}"),
            None => println!("depth of field stays on: turning it off needs the retail build"),
        }
    }
    if dev.slot2_demand {
        match slot2_hooks {
            Some(s) => {
                // SAFETY: `for_build` found the table's bytes in the mapped image, which no write
                // above touches, and no title thread runs yet.
                unsafe { crate::slot2::place(base, s) }
                    .map_err(|refused| anyhow::anyhow!("slot 2 on demand could not be hooked: {refused}"))?;
                println!("slot2          on demand: the heap's 5 allocator functions and 2 calls placed (dev.slot2_demand)");
            }
            None => println!("slot2          dev.slot2_demand needs the retail build: left as it is"),
        }
    }
    if dev.marks {
        match render_phases_hook {
            Some(phases) => {
                let mapped = Mapped { base, size };
                if let Err(why) = phases.verify(&mapped) {
                    tracing::warn!(%why, "render phases: prologue mismatch; marks will report phase=\"none\"");
                } else {
                    // SAFETY: the retail image is mapped, `phases.verify` matched `phases.invoke`
                    // bytes above, phase records passed to `frame_render_phase_invoke` are
                    // readable through `phases.id + 4`, and no title thread runs yet.
                    match unsafe {
                        pengvin_loader::render_phases::install(
                            base,
                            phases.invoke.rva,
                            phases.invoke.entry,
                            phases.invoke.rip_relative,
                            phases.id,
                            phases.names,
                        )
                    } {
                        Ok(()) => println!("render phases  hooked ({} labels)", phases.names.len()),
                        Err(why @ pengvin_loader::render_phases::InstallError::WrittenButUnprotected(_)) => {
                            tracing::warn!(%why, "render phases: detour is active and the title's code page stays writable for this run; phase tracking stays enabled");
                        }
                        Err(why) => tracing::warn!(%why, "render phases: detour refused; marks will report phase=\"none\""),
                    }
                }
            }
            None => tracing::warn!(%hash, "render phases: no hook table for this build; marks will report phase=\"none\""),
        }
    }
    stop_at_a_lost_wake();
    let mut line = format!("\"{}\"", exe.file_name().unwrap_or_default().to_string_lossy());
    for arg in pengvin_hle::runtime::title_args() {
        line.push(' ');
        line.push_str(arg);
    }
    pengvin_win32::crt::set_command_line(&line);
    let entry = base + title.main.info.entry_rva as usize;
    let stack = usize::try_from(title.main.info.stack_reserve).unwrap_or(usize::MAX).max(8 << 20);
    let dlls: Vec<(String, usize, u32)> = title
        .dlls
        .iter()
        .map(|d| (d.name.clone(), d.image_base as usize, d.info.entry_rva))
        .collect();
    let accounts = pengvin_gpu::start_memory_accounts()
        .inspect_err(|why| tracing::warn!(%why, "card memory: could not start the reporting thread"))
        .ok();
    let marks = pengvin_gpu::start_marks();
    if matches!(mode, Mode::Execute { play: true, .. }) {
        crate::light::install(settings.run.performance_history);
    }
    let main = std::thread::Builder::new()
        .name("title main".into())
        .stack_size(stack)
        .spawn(move || -> Result<Result<u32, u32>> {
            let _registered = pengvin_linux::thread::register_current(
                pengvin_linux::thread::Class::Title { priority: 0 },
                "title main",
            )
            .map_err(anyhow::Error::msg)?;
            let (low, high) = stack_bounds();
            let teb = pengvin_loader::TebPeb::enter(low, high)?;
            let ran = pengvin_win32::thread::run_catching_exit(|| -> Result<u32> {
                for (name, dll_base, entry_rva) in &dlls {
                    pengvin_loader::run_module_tls_callbacks(*dll_base, pengvin_loader::DLL_PROCESS_ATTACH);
                    if *entry_rva == 0 {
                        pengvin_loader::module_attached(*dll_base);
                        continue;
                    }
                    // SAFETY: the DLL's entry point, its imports bound; `reserved` non-null as for a
                    // DLL loaded with the executable.
                    let dll_main: extern "win64" fn(usize, u32, usize) -> i32 =
                        unsafe { std::mem::transmute(dll_base + *entry_rva as usize) };
                    if dll_main(*dll_base, pengvin_loader::DLL_PROCESS_ATTACH, 1) == 0 {
                        anyhow::bail!("{name}'s DllMain refused DLL_PROCESS_ATTACH");
                    }
                    pengvin_loader::module_attached(*dll_base);
                    println!("attached       {name}");
                }
                if let Some(what) = pengvin_hle::modules::fidelityfx::attach().map_err(|why| anyhow::anyhow!("upscaler: {why}"))? {
                    println!("upscaler: {what}");
                }
                pengvin_loader::run_module_tls_callbacks(base, pengvin_loader::DLL_PROCESS_ATTACH);
                pengvin_loader::module_attached(base);
                println!(
                    "entry          {entry:#x} on a thread with TEB {:#x}, stack {} MiB",
                    teb.teb_base() as usize,
                    stack >> 20
                );
                // SAFETY: the image's entry point, its imports bound; it is title code from here.
                let start: extern "win64" fn() -> u32 = unsafe { std::mem::transmute(entry) };
                Ok(start())
            });
            let ended = match ran {
                Ok(returned) => Ok(returned?),
                Err(code) => {
                    pengvin_win32::thread::retire_current_thread(code);
                    Err(code)
                }
            };
            drop(teb);
            Ok(ended)
        })?;
    let code = match main
        .join()
        .ok()
        .ok_or_else(|| anyhow::anyhow!("title main thread panicked"))??
    {
        Ok(code) => code,
        Err(code) => {
            println!("title main thread ended with ExitThread({code}); the title runs on");
            loop {
                std::thread::park();
            }
        }
    };
    finish_play();
    crate::stream_pager::startup::seal_for_exit();
    drop(marks);
    drop(accounts);
    drop(title);
    println!("title exited with {code}");
    println!("{}", pengvin_gpu::um::virtual_alloc_report());
    Ok(())
}

struct Mapped {
    base: usize,
    size: usize,
}

impl pengvin_game::hooks::Image for Mapped {
    fn bytes_at(&self, rva: usize, len: usize) -> Option<&[u8]> {
        if rva.checked_add(len)? > self.size {
            return None;
        }
        // SAFETY: the image of `size` bytes stays mapped for the process.
        Some(unsafe { std::slice::from_raw_parts((self.base + rva) as *const u8, len) })
    }
}

fn package_dll(dll: &str) -> bool {
    let lower = dll.to_ascii_lowercase();
    let runtime = lower.starts_with("vcruntime140") || lower.starts_with("msvcp140");
    let system = lower == "combase.dll"
        || pengvin_win32::claims(dll)
        || (pengvin_hle::HostPolicy::default().allows(dll) && !runtime);
    !system && !pengvin_hle::registry().iter().any(|m| m.serves(dll))
}

fn absent_title_dlls(imported: &[&str], mapped: &[&str], missing: &[&str]) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let unbound = missing.iter().any(|m| {
            m.split_once('!').is_some_and(|(from, _)| from.eq_ignore_ascii_case(dll))
        });
        if unbound
            && package_dll(dll)
            && !mapped.iter().any(|m| m.eq_ignore_ascii_case(dll))
            && !absent.iter().any(|a| a.eq_ignore_ascii_case(dll))
        {
            absent.push(dll.to_owned());
        }
    }
    absent
}

fn stop_at_a_lost_wake() {
    let _ = std::thread::Builder::new().name("pengvin-lost-wakes".into()).spawn(|| {
        let mut told = 0;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let (lost, tid) = pengvin_linux::wait::lost();
            if lost > told {
                told = lost;
                tracing::error!(lost, tid, "a wait slept on what it waited for while it was ready: a lost wake, which the wait's look ended");
            }
        }
    });
}

fn stack_bounds() -> (usize, usize) {
    // SAFETY: reads this thread's own attributes into a zeroed struct, then frees them.
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            return (0, 0);
        }
        let (mut addr, mut size) = (std::ptr::null_mut(), 0);
        libc::pthread_attr_getstack(&attr, &mut addr, &mut size);
        libc::pthread_attr_destroy(&mut attr);
        (addr as usize, addr as usize + size)
    }
}

/// Effective boot render size: FSR 4 drives renderer 7 when active; otherwise renderer 6 uses
/// `OWN_SCALE` (as patched by `pengvin_menu` or `display.render_scale`). Only without the menu does
/// `+0x94` stay at `max(2/3, scale)`; the menu's size hooks take the largest size from the render
/// size, so a scale it wrote is used as-is.
fn boot_render_size(
    output: (u32, u32),
    fsr4: Option<pengvin_loader::resolution::Fsr4Preset>,
    menu_scale: Option<f32>,
    asked_scale: Option<f32>,
) -> Option<(u32, u32)> {
    const TITLE_SCALE: f32 = 2.0 / 3.0;
    let scale = fsr4
        .map(pengvin_loader::resolution::Fsr4Preset::scale)
        .or_else(|| asked_scale.map(|asked| menu_scale.unwrap_or_else(|| asked.max(TITLE_SCALE))))
        .or(menu_scale)?;
    Some(pengvin_loader::pool_sizes::render_size(output, scale))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reported_display_follows_what_the_patches_applied() {
        use pengvin_loader::resolution::{Fsr4Preset, RenderScale, Upscaler};

        let half = RenderScale::new(0.5).ok();
        let cases = [
            ("the title's upscaler at half render scale", Some((1920, 1080)), None, (Upscaler::Title, Fsr4Preset::Quality, half, true), ([1920, 1080], [960, 540], "title")),
            ("fsr4 quality applied", Some((1920, 1080)), Some((Fsr4Preset::Quality, true)), (Upscaler::Fsr4, Fsr4Preset::Quality, None, true), ([1920, 1080], [1280, 720], "fsr4:quality")),
            ("an applied preset beats the manual scale", Some((1920, 1080)), Some((Fsr4Preset::Quality, true)), (Upscaler::Fsr3, Fsr4Preset::Quality, half, true), ([1920, 1080], [1280, 720], "fsr3:quality")),
            ("requested but the patch did not apply", Some((1920, 1080)), Some((Fsr4Preset::Quality, false)), (Upscaler::Fsr4, Fsr4Preset::Quality, half, true), ([1920, 1080], [960, 540], "title")),
            ("off renders at the output size over a scale", Some((1920, 1080)), None, (Upscaler::Off, Fsr4Preset::Quality, half, true), ([1920, 1080], [1920, 1080], "off")),
            ("the pause-menu page sets the title's upscaler quality", Some((1920, 1080)), None, (Upscaler::Title, Fsr4Preset::Balanced, None, true), ([1920, 1080], [1128, 634], "title")),
            ("the title's upscaler stops at half", Some((1920, 1080)), None, (Upscaler::Title, Fsr4Preset::UltraPerformance, None, true), ([1920, 1080], [960, 540], "title")),
            ("without the page the quality does not apply", Some((1920, 1080)), None, (Upscaler::Title, Fsr4Preset::Balanced, None, false), ([1920, 1080], [1920, 1080], "title")),
            ("the output was refused", None, None, (Upscaler::Off, Fsr4Preset::Quality, None, true), ([3840, 2160], [3840, 2160], "off")),
        ];
        for (case, applied, fsr4, (upscaler, quality, render_scale, menu), (output, render, name)) in cases {
            let mut settings = crate::settings::Settings::default();
            settings.display.upscaler = upscaler;
            settings.display.upscaler_quality = quality;
            settings.display.render_scale = render_scale;
            settings.title.menu = menu;
            let report = display_report(applied, fsr4, &settings);
            assert_eq!(
                (report.output, report.render, report.upscaler.as_str()),
                (output, render, name),
                "case {case}"
            );
        }
    }

    #[test]
    fn deltas_use_the_level_at_the_start_and_reject_a_mid_window_change() {
        let full = pengvin_core::bench_stats::summarize_intervals([20_000_000]).unwrap();
        let ultra = pengvin_core::bench_stats::summarize_intervals([25_000_000]).unwrap();
        let reports = BenchmarkReports {
            shown: None,
            previous: BTreeMap::from([
                (Level::Full, (MenuGraphics::Disabled, full)),
                (Level::Ultra, (MenuGraphics::Disabled, ultra)),
            ]),
        };
        // The payload carries the history: the global flight is already over when the card is built.
        pengvin_core::hud::finish_flight();
        let mut results = BenchmarkResults {
            run_id: "fixture".into(),
            origin: pengvin_loader::script_hook::BenchmarkOrigin::InGame,
            samples: Vec::new(),
            windows: vec![pengvin_core::bench_stats::SegmentWindow { segment: Segment::Measured, start_ns: 10, end_ns: 20 }],
            hud_changes: vec![(0, Level::Ultra), (9, Level::Full)],
        };
        let prior = reports.comparable(results_hud_level(&results), &MenuGraphics::Disabled).unwrap();
        assert_eq!(prior.mean_fps, 50.0);
        results.hud_changes.extend([(11, Level::Ultra), (12, Level::Full)]);
        assert!(reports.comparable(results_hud_level(&results), &MenuGraphics::Disabled).is_none());
    }

    #[test]
    fn failed_export_replaces_the_provisional_verdict_and_stays_on_its_run() {
        let system = crate::benchmark::stats::test_fixture::complete_run(&[16]).provenance;
        let mut session: ResultsSession = serde_json::from_value(serde_json::json!({
            "system": system,
            "runs": [
                {"run_id": "session-1", "state": "saved", "path": "/local/session-1.json",
                 "provisional_verdict": {"status": "yes"}, "final_verdict": {"status": "yes"}},
                {"run_id": "session-2", "state": "failed", "path": null,
                 "provisional_verdict": {"status": "yes"},
                 "final_verdict": {"status": "not_shown", "reasons": []}}
            ]
        }))
        .unwrap();

        let failed = completed_export(session.take_run("session-2"));
        let saved = completed_export(session.take_run("session-1"));

        assert_eq!(failed.state, ResultsExportState::Failed);
        assert_eq!(failed.verdict, ResultsVerdict::No);
        assert!(failed.path.is_none());
        assert_eq!(saved.state, ResultsExportState::Saved);
        assert_eq!(saved.verdict, ResultsVerdict::Yes);
        assert_eq!(
            saved.path.as_deref(),
            Some(Path::new("/local/session-1.json"))
        );
    }

    #[test]
    fn boot_render_size_follows_active_upscaler_and_scale_precedence() {
        use pengvin_loader::resolution::Fsr4Preset;

        let cases = [
            ("4k_stock_no_overrides", (3840, 2160), None, None, None, None),
            // #2072: menu disabling built-in upscaler raises OWN_SCALE to 1.0 even when fsr4 is off.
            ("4k_menu_native_fsr4_off", (3840, 2160), None, Some(1.0), None, Some((3840, 2160))),
            ("4k_menu_ultra_quality_fsr4_off", (3840, 2160), None, Some(1.0 / 1.3), None, Some((2952, 1660))),
            ("4k_menu_quality_fsr4_off", (3840, 2160), None, Some(2.0 / 3.0), None, Some((2560, 1440))),
            ("4k_menu_perf_copies_largest_scale", (3840, 2160), None, Some(0.5), None, Some((1920, 1080))),
            ("4k_asked_render_scale_without_menu", (3840, 2160), None, None, Some(1.0), Some((3840, 2160))),
            ("4k_asked_below_two_thirds_keeps_largest_at_two_thirds", (3840, 2160), None, None, Some(0.5), Some((2560, 1440))),
            ("8k_wide_asked_below_two_thirds_keeps_largest_at_two_thirds", (7680, 2160), None, None, Some(0.5), Some((5120, 1440))),
            // The menu's size hooks take the largest size from the render size, so its scale is not raised.
            ("8k_wide_menu_scale_below_two_thirds_is_used_as_is", (7680, 2160), None, Some(0.5), None, Some((3840, 1080))),
            ("8k_wide_menu_scale_beats_a_different_asked_scale", (7680, 2160), None, Some(0.75), Some(0.5), Some((5760, 1620))),
            ("4k_fsr4_quality_overrides_menu_native", (3840, 2160), Some(Fsr4Preset::Quality), Some(1.0), None, Some((2560, 1440))),
            ("4k_fsr4_quality_overrides_asked_scale", (3840, 2160), Some(Fsr4Preset::Quality), None, Some(1.0), Some((2560, 1440))),
            ("4k_fsr4_native_overrides_menu_perf", (3840, 2160), Some(Fsr4Preset::NativeAA), Some(0.5), None, Some((3840, 2160))),
        ];
        for (name, output, fsr4, menu_scale, asked_scale, want) in cases {
            assert_eq!(boot_render_size(output, fsr4, menu_scale, asked_scale), want, "case {name}");
        }
    }
}
