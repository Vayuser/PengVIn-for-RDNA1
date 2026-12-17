use std::path::Path;

use anyhow::{Context, Result};

pub enum Mode {
    Bind { imports: bool },
    Execute,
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
    let dir = crate::settings::get().paths.fsr4();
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

pub fn run(exe: &Path, mode: Mode) -> Result<()> {
    use pengvin_hle::{HleResolver, HostPolicy};

    let (execute, imports) = match mode {
        Mode::Bind { imports } => (false, imports),
        Mode::Execute => (true, false),
    };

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
        pengvin_win32::psm::end_on_signals().map_err(anyhow::Error::msg)?;
    }
    pengvin_hle::runtime::set_title(pengvin_hle::runtime::Title { storage, ..title });
    println!("console        {}", pengvin_hle::console::current().name());

    if execute && crate::pengvin_menu::enabled() {
        crate::pengvin_menu::prepare_boot_output(&saves);
    }
    let fsr4 = if execute { fsr4_asked() } else { None };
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
    let gate_hooks = if hash.eq_ignore_ascii_case(pengvin_game::RETAIL_BLAKE3) {
        let mapped = Mapped { base, size };
        let hooks = pengvin_game::hooks::for_build(&hash, &mapped)
            .map_err(|refused| anyhow::anyhow!("the hook table does not fit the mapped image: {refused}"))?;
        mips_hooks = hooks.mips.as_ref();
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
    if let Some(ms) = pengvin_loader::frame_rate::asked_interval_ms() {
        use pengvin_loader::frame_rate::{Patched, SITES, apply, title_interval_us, title_rate};
        let rate = title_rate(ms);
        let done = unsafe { apply(base, size, rate, &SITES) };
        let patched = done.iter().filter(|d| **d == Patched::Done).count();
        println!(
            "frame rate: our clock {ms} ms; the title's rate {rate} ({patched} of {} reads of its setting patched; it asks for {} us at 60 Hz)",
            SITES.len(),
            title_interval_us(rate, false)
        );
    }
    if hash.eq_ignore_ascii_case(pengvin_game::RETAIL_BLAKE3) {
        // SAFETY: the supported image is mapped and its entry point has not run.
        unsafe { pengvin_loader::pad_effects::install_asked(base, size) };
        unsafe { pengvin_loader::haptics::install_asked(base, size) };
    }
    let output = crate::pengvin_menu::boot_state()
        .map(|state| (state.rx, state.ry))
        .or_else(pengvin_loader::resolution::asked_output);
    if !(crate::pengvin_menu::enabled() && crate::pengvin_menu::apply_boot_ultrawide(base, fsr4.is_some())) {
        unsafe { pengvin_loader::resolution::apply_asked(base, size, output) };
    }
    unsafe { pengvin_loader::resolution::apply_even_render_size(base, size, output) };
    if let Some(preset) = fsr4 {
        unsafe { pengvin_loader::resolution::apply_fsr4(base, size, preset) };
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
    unsafe { pengvin_loader::script_hook::install_asked(base, &title.main.info, pengvin_gpu::presents) };
    let output = output.unwrap_or_else(pengvin_loader::resolution::output);
    let render = fsr4.map(|preset| pengvin_loader::pool_sizes::render_size(output, preset.scale()));
    // SAFETY: the image stays mapped and nothing of it has run yet.
    unsafe { pengvin_loader::pool_sizes::apply(base, size, render) };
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
                if let Some(what) = pengvin_hle::modules::fidelityfx::attach().map_err(|why| anyhow::anyhow!("fsr4: {why}"))? {
                    println!("fsr4: {what}");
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
