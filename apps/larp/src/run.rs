use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    title_args: &[String],
) -> Result<()> {
    use std::sync::Arc;
    use larp_hle::{HleResolver, HostPolicy};
    use larp_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    // `LARP_CPU_EMULATE=<n>` (off by default): the process on its first `n`
    // logical processors, a smaller CPU, before anything here starts a thread.
    larp_gpu::cpus::emulate_at_start();
    dpi_aware();
    // A title that relaunched itself: the old process must be gone first.
    larp_hle::modules::lifecycle::wait_for_previous();
    // One game at a time: a second copy brings the first to the front and ends (`once`).
    if execute && crate::once::game_should_end() {
        return Ok(());
    }
    let cfg = larp_core::Config::load()?;
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let prepared = larp_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    match larp_game::identify(&hash) {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }
    // Ours, where the line above is the game's: a tester's log says which build made it.
    println!("mangrove       {}", crate::summary::build_stamp());
    println!("allocator      {}", larp_gpu::allocator());
    // Which fixes this run has on (`larp_game::testfixes`): testers send this log.
    if let Some(plan) = larp_game::testfixes::at_start() {
        println!("{}", plan.line());
        if let Some(unknown) = plan.unknown_line() {
            println!("{unknown}");
        }
    }

    let images = cfg.cache_subdir("images")?;
    larp_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    // Our replacement shaders, before the title starts.
    larp_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    // DirectStorage's decoded results, beside the translations.
    larp_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    let image = larp_loader::load(&prepared, &images)?;
    // The title's watchdog is fed while a draw or dispatch waits for its
    // pipeline (`larp_gpu::pipeline`, "wait for every pipeline").
    if let Some(heartbeat) = larp_loader::watchdog_heartbeat(image.base(), &prepared.original_hash) {
        larp_hle::modules::d3d12x::feed_watchdog_at(heartbeat);
    }
    quiet_title_watchdog(image.base(), &prepared.original_hash);
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: one run's memory map).
    drop(prepared);
    drop(original);
    larp_hle::runtime::set_main_image(image.base());
    larp_hle::runtime::set_image_path(image.base(), exe);
    larp_hle::modules::kernel::set_title_args(exe, title_args);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // Where Reflex 2 Frame Warp looks for NVIDIA's library first (`larp_gpu::framewarp`).
    larp_gpu::framewarp::set_game_dir(title_dir);
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = larp_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    larp_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    larp_hle::modules::files::mount_at('T', &temp);
    // The PC key icons (`LARP_PC_ICONS`) and any file overlay of the user's,
    // before the title opens a file.
    crate::pc_icons::start(title_dir);
    larp_hle::runtime::set_title(larp_hle::runtime::Title { storage, ..title });
    larp_hle::console::set(match console {
        Console::SeriesX => larp_hle::console::Console::SeriesX,
        Console::SeriesS => larp_hle::console::Console::SeriesS,
    });
    println!("console        {}", larp_hle::console::current().name());
    larp_hle::cardmem::ask(card_budget.map(|mb| mb << 20));
    let dlls = larp_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        larp_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    // The title's Bink exports go through the movie skipper when
    // LARP_SKIP_BINK / LARP_SKIP_INTRO ask for it (bound as before otherwise).
    let with_dlls = larp_hle::modules::bink::SkipMovies { inner: &with_dlls };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    show(&exe_name, image.bind_imports(&with_dlls, policy)?);
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    // Which processors title threads run on, before anything starts one.
    larp_hle::modules::placement::start();
    // The settings file before the hooks that read it.
    larp_hle::settings::load(larp_hle::runtime::title().settings_file());
    larp_loader::report_crashes();
    larp_loader::add_crash_lines(larp_gpu::crash_note);
    larp_loader::add_address_lines(crash_address);
    // `LARP_CRASH_LOG=<file>` (the launcher's, beside the game's log), else beside the title's data.
    let crashes = std::env::var_os("LARP_CRASH_LOG").filter(|f| !f.is_empty()).map(std::path::PathBuf::from);
    larp_loader::log_crashes_to(crashes.unwrap_or_else(|| temp.with_file_name("crashes.log")));
    larp_hle::modules::kernel::report_host_aborts();
    larp_hle::modules::kernel::save_pipelines_on_console_close();
    larp_hle::runtime::use_console_timers();
    // Every thread's stack when the title stops for good (the stall observer).
    larp_hle::modules::d3d12x::stacks_at_stall(larp_loader::dump_stacks);
    larp_loader::freeze_name_start(larp_loader::FreezeAsks {
        frame: larp_gpu::frame::current,
        draws: larp_gpu::frame::draws,
        reset_ms: larp_gpu::cardmem::reset_ago_ms,
        roles: larp_gpu::jobprio::roles,
    });
    #[cfg(feature = "diagnostics")]
    diagnostics();
    // Before any hook: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    crate::subrender::recording_threads(&hash, image.base());
    bvh_builder(&image, &hash)?;
    crate::hooks::constant_uploads(&hash, image.base());
    crate::hooks::tint_lookup_exit(&hash, image.base());
    crate::hooks::stream_for_output(&hash, image.base());
    crate::hooks::hair_tile_shadows(&hash, image.base());
    crate::hooks::audio_mix_unlock(&hash, image.base());
    crate::audiodry::install(&hash, image.base());
    crate::gi_lower::install(&hash, image.base());
    crate::hooks::capacities(&hash, image.base());
    // More parallel-for batch contexts (the int3 at title+0x8F67E7 under CPU starvation; LARP_JOBPOOL_SCALE,
    // default 4, 1/0/off as the title has it).
    crate::jobpool::install(&hash, image.base());
    crate::pieces::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::stream_pager(&hash, image.base(), stream_budget.map(|mb| mb << 20)).map_err(anyhow::Error::msg)?;
    crate::mips::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::streamed_final(&hash, image.base());
    larp_hle::mouselook::install_for(&hash, image.base());
    // Task-graph join wake (`LARP_JOIN_WAKE=1`, off by default; tequila 0.5.1 port): byte-checked
    // entry hooks on the title's join and its end.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { larp_hle::joinwake::install(&hash, image.base(), None) };
    // SAFETY: as above.
    unsafe { larp_hle::drawmask::install(&hash, image.base()) };
    // `LARP_SPIN_YIELD=1` (off by default): the wait for the slot before in the title's event queue
    // gives its processor away.
    // SAFETY: as above.
    unsafe { larp_hle::spinyield::install(&hash, image.base()) };
    // `LARP_COMMIT_YIELD=1` (off by default): so does the wait for another thread's pool commit.
    // SAFETY: as above.
    unsafe { larp_hle::commityield::install(&hash, image.base()) };
    // `LARP_CHUNKS=1` (off by default): pipelines made ahead by where the player stands.
    larp_hle::modules::d3d12x::chunks_install(image.base(), &hash);
    // SAFETY: the mapped title image `hash` names, before the title runs.
    unsafe { crate::first_person_fov::install(&hash, image.base()) };
    // `LARP_GC_*=1` (each off by default): processor-time patches in the title's code.
    crate::gamecode::install(&hash, image.base());
    // ,  (each off by default): byte-checked guards against two crashes.
    crate::titleguards::install(&hash, image.base());
    // `LARP_RECSET_GUARD=report|1` (off by default): the title's 16-bit record-set overflow.
    // SAFETY: the mapped title image `hash` names, before the title runs.
    unsafe { crate::recguard::install(&hash, image.base(), image.info().size_of_image as usize) };
    // `LARP_CONSTANT_HEAP_PROBE=1` (off by default): counts the title's constant heap running out; log only.
    crate::constantheap::install(&hash, image.base());
    // `LARP_FRAME_POOL_WAIT=1`, `LARP_LEAVING_GUARD=1` (each off by default): two byte-checked guards.
    crate::palmguards::install(&hash, image.base(), image.info().size_of_image as usize);
    // `LARP_EARLY_FLIP=count` (log only) or `=1` (both off by default): the next frame begins before this one's tail.
    crate::earlyflip::install(&hash, image.base(), image.info().size_of_image as usize);
    // `LARP_TITLE_CODE=1`, `LARP_HAIR_TILE_SHADOWS=1` (each off by default): byte-checked patches of the title's hot loops.
    crate::title_code::install(&hash, image.base(), image.info());
    crate::hooks::render_phases(&hash, image.base());
    crate::hooks::fence_wait(&hash, image.base());
    crate::hooks::render_phases_create(&hash, image.base());
    crate::hooks::reflex(&hash, image.base());
    crate::hooks::global_tables(&hash, image.base());
    crate::hooks::descriptor_tables(&hash, image.base());
    crate::hooks::wcheap_final(&hash, image.base());
    dlss(&hash, &image)?;
    // The line on Reflex 2 Frame Warp's library, said by NGX's set-up where it ran.
    larp_gpu::framewarp::log_discovery();
    crate::hooks::view_pool_free(&hash, image.base());
    crate::hooks::stream_band_choice(&hash, image.base());
    crate::hooks::settings(&hash, image.base());
    crate::hooks::settings_menu(&hash, image.base());
    crate::hooks::range_allocator(&hash, image.base());
    crate::hooks::range_merge_guard(&hash, image.base());
    crate::hooks::rain_height_range(&hash, image.base());
    crate::copyback::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    #[cfg(feature = "diagnostics")]
    crate::hooks::mip_counts(&hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::speech(&hash, image.base());
    crate::hooks::video_planes(&hash, image.base());
    crate::heap_events::heap_events(&hash, image.base());
    crate::poolfix::install(&hash, image.base());
    crate::weather::install(&hash, image.base());
    crate::rain::install(&hash, image.base(), image.info().size_of_image as usize, crate::weather::updates_hooked());
    // `LARP_BENCH`: the bench's native table and its tick hook (on the title's PLAYER_PED_ID).
    // SAFETY: the mapped title image, before any title code runs; `install` checks the bytes it changes.
    // The money menu runs its queued action on that same tick (the game's script thread).
    if !std::env::var("LARP_MONEY_MENU").is_ok_and(|v| matches!(v.trim(), "0" | "off")) {
        larp_hle::bench::want_tick();
    }
    larp_hle::speedo::install();
    unsafe { larp_hle::bench::install(image.base()) };
    // Ultrawide (`ultrawide = on | auto`, off by default): after every hook above, so code one of
    // them changed is seen and nothing is patched then.
    crate::ultrawide::install(&hash, image.base());
    // Last of the hooks: it checks that no other hook stands at its places.
    crate::hooks::protagonist_swap(image.base());
    crate::hooks::money_menu(image.base());
    crate::hooks::hitch_sample(image.base());
    // The Mangrove folder's mods\ (`crate::mods`): after Mangrove's own hooks, before title code.
    crate::mods::load_folder_mods(image.base(), u64::from(image.info().size_of_image));
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    larp_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // Host DLLs a benchmark brings (VIrage's ScriptHook VI), told about the mapped title before
    // its code runs.
    load_host_dlls(image.base(), u64::from(image.info().size_of_image), exe);
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls, larp_hle::modules::placement::title_thread)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    println!("title exited with {code}");
    Ok(())
}

/// The title's calls into the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`) go to `larp_gpu::bvh`, which answers the prebuild with the host's
/// sizes and the build, rehydrate and copy calls with host structures alone (the prebuild with
/// the DLL's own when the host has no ray tracing), and the title's structure memory is the
/// layer's buffers (`crate::hooks::bvh_memory`). Only if all four imports are there and both
/// memory functions are detoured; else no import is touched (a detour placed runs the function
/// as it was), and nothing builds the title's structures.
fn bvh_builder(image: &larp_loader::LoadedImage, hash: &str) -> Result<()> {
    use larp_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@";
    let imports = [
        (PREBUILD, bvh::prebuild as *const () as usize),
        ("?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::build as *const () as usize),
        ("?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::rehydrate as *const () as usize),
        ("?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@", bvh::copy as *const () as usize),
    ];
    // All four first: one missing, or bound to nothing (the prebuild's is called without host
    // ray tracing), leaves every slot as it was.
    let bound = |symbol: &str| image.bound_import(DLL, symbol).is_some_and(|(_, at)| at != 0);
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!("hook: none for the ray-tracing structure builder: no bound import {missing}");
        return Ok(());
    }
    if !crate::hooks::bvh_memory(hash, image.base()) {
        tracing::warn!("hook: none for the ray-tracing structure builder: its structure memory's functions are not detoured");
        return Ok(());
    }
    let mut console_prebuild = 0;
    for (symbol, entry) in imports {
        let original = image.hook_import(DLL, symbol, entry)?;
        if symbol == PREBUILD {
            console_prebuild = original.unwrap_or(0);
        }
        tracing::debug!("hook: {symbol} (host ray tracing)");
    }
    bvh::now_hooked(console_prebuild);
    Ok(())
}

/// Unless `LARP_UPSCALER=off`: the title's FidelityFX upscaler is answered
/// by DLSS or FSR (`larp_gpu::dlss`, `larp_gpu::fsr`): the four
/// FidelityFX imports go to the layer and the title's upscaler pick is
/// detoured to the FidelityFX path. Everything is checked first (the build's
/// hooks, the imports, NGX and AMD's runtime on the host device); each of
/// the two missing is said, and with neither the title is left as it is.
fn dlss(hash: &str, image: &larp_loader::LoadedImage) -> Result<()> {
    use larp_hle::dlss;
    // The title's own upscaler is in use with the upscaler off and while the
    // settings pick it at a frame reset, so its sizes are hooked whatever is
    // asked at the start (larpcity larp acbe232e).
    if let Some(mode) = larp_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode) {
        crate::hooks::own_upscaler_sizes(image.base(), &mode);
    }
    if !dlss::wanted() {
        return Ok(());
    }
    let not_used = |why: &str| {
        println!("dlss           not used: {why}");
        dlss::not_used(why);
    };
    const DLL: &str = "amd_fidelityfx_loader_xbox";
    let Some(mode) = larp_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode) else {
        not_used("no hooks for this build (the upscaler's pick)");
        return Ok(());
    };
    let imports = [
        ("ffxCreateContext", dlss::create_context as *const () as usize),
        ("ffxDestroyContext", dlss::destroy_context as *const () as usize),
        ("ffxDispatch", dlss::dispatch as *const () as usize),
        ("ffxQuery", dlss::query as *const () as usize),
    ];
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| image.bound_import(DLL, symbol).is_none()) {
        not_used(&format!("no import {missing}"));
        return Ok(());
    }
    // Each upscaler readied by itself: one missing leaves the other.
    let mut ready = false;
    for (upscaler, name, prepared) in [(dlss::DLSS, "DLSS", dlss::prepare()), (dlss::FSR, "FSR", larp_hle::fsr::prepare())] {
        match prepared {
            Ok(line) => {
                println!("dlss           {name}: {line}");
                ready = true;
            }
            Err(why) => {
                println!("dlss           {name} not there: {why}");
                dlss::missing(upscaler, &why);
            }
        }
    }
    if !ready {
        not_used("neither DLSS nor FSR is there");
        return Ok(());
    }
    // DLSS Ray Reconstruction: where it answers at the start, the title's
    // denoisers it replaces are held off before any program is translated.
    for line in dlss::rr_start() {
        println!("dlss rr        {line}");
    }
    // The imports first: only the FidelityFX path calls them, and it is not
    // taken until the pick is detoured. The console's FidelityFX code is
    // never called.
    for (symbol, entry) in imports {
        image.hook_import(DLL, symbol, entry)?;
        tracing::debug!("hook: {symbol} (LARP_UPSCALER)");
    }
    if crate::hooks::upscaler_mode(image.base(), &mode) {
        // Frame generation goes by the upscaler dispatch's inputs.
        crate::hooks::camera_source(hash, image.base());
        // Each generator's answer: DLSS's where Streamline is set up,
        // AMD's where its runtime loads (`larp_hle::ffx::prepare`).
        for line in larp_hle::dlssfg::prepare() {
            println!("dlss           {line}");
        }
    }
    Ok(())
}

/// The debugging aids (README): scheduled stack dumps.
#[cfg(feature = "diagnostics")]
fn diagnostics() {
    larp_loader::dump_stacks_on_schedule();
    larp_hle::modules::audio::timing_probe();
}

/// DLLs the host or our runtime provide are never taken from the title.
fn title_dll(host: &larp_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !larp_hle::registry().iter().any(|m| m.serves(dll))
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
struct LateDlls {
    host: larp_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: larp_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, larp_loader::LoadedImage)>>,
    lock: LoaderLock,
}

impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, larp_loader::BindReport),
    ) -> Result<Option<usize>> {
        use larp_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = larp_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = larp_hle::HleResolver::new(self.host.clone());
                let old = larp_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = larp_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                // As at startup: Bink imports of DLLs loaded later too.
                let resolver = larp_hle::modules::bink::SkipMovies { inner: &resolver };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        // Released on every path out of `hold`, including a panicking `f`:
        // otherwise a panic inside a DLL load leaves the count at 1 and the
        // owner at a dead thread, and every later `hold` waits forever (#2198).
        struct Release<'a>(&'a LoaderLock);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                let mut owner = self.0.owner.lock().unwrap_or_else(|e| e.into_inner());
                owner.1 -= 1;
                if owner.1 == 0 {
                    owner.0 = None;
                    self.0.free.notify_one();
                }
            }
        }
        let _release = Release(self);
        f()
    }
}

#[cfg(test)]
mod loader_lock_tests {
    use super::LoaderLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    #[test]
    fn hold_releases_the_lock_when_the_closure_panics() {
        let lock = Arc::new(LoaderLock::default());
        let panicked = {
            let lock = lock.clone();
            let hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(|_| {}));
            let result = std::thread::spawn(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    lock.hold(|| panic!("dll load failed"))
                }))
            })
            .join()
            .expect("the worker thread itself must not panic");
            std::panic::set_hook(hook);
            result
        };
        assert!(panicked.is_err(), "the panic must propagate out of hold");

        let counter = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let worker = {
            let lock = lock.clone();
            let counter = counter.clone();
            std::thread::spawn(move || {
                lock.hold(|| {
                    counter.fetch_add(1, Ordering::SeqCst);
                });
                let _ = tx.send(());
            })
        };
        assert!(
            rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "hold() deadlocked after a panicking load"
        );
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        let _ = worker.join();
    }
}

/// The process sees screens in their own pixels (per-monitor DPI awareness,
/// v2), before it makes any window: with Windows' scaling above 100 %, a
/// process that declared nothing is given a screen smaller than it is, its
/// window is fitted into that and the system stretches the picture back up.
/// `LARP_DPI_AWARE=0` leaves the process as it was.
fn dpi_aware() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetProcessDpiAwarenessContext(value: isize) -> i32;
    }
    /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
    const PER_MONITOR_AWARE_V2: isize = -4;
    if std::env::var("LARP_DPI_AWARE").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    // SAFETY: a setting of this process, made before any of its windows.
    let ok = unsafe { SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2) };
    if ok == 0 {
        println!("dpi            not set (the process already has its awareness)");
    } else {
        println!("dpi            per-monitor aware: windows and the screen in their own pixels");
    }
}

/// `VICTORY_LOAD_DLLS` / `LARP_LOAD_DLLS` = `<path>;<path>`: each host DLL is loaded and its
/// `victory_on_title_mapped(&TitleInfo)` export called, if it has one, before any title code
/// runs (VIctory's interface, as ScriptHook VI's `load_host_dlls.patch` has it; the VIrage
/// benchmark brings ScriptHook VI this way, user 12-13). A DLL that fails to load, has no such
/// export or returns nonzero is logged and skipped; the title runs on.
fn load_host_dlls(base: usize, size: u64, exe: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    #[repr(C)]
    struct TitleInfo {
        struct_size: u32,
        version: u32,
        image_base: *mut core::ffi::c_void,
        image_size: u64,
        exe_path: *const u16,
    }
    let Some(list) = ["LARP_LOAD_DLLS", "VICTORY_LOAD_DLLS"].iter().find_map(|n| std::env::var(n).ok()) else {
        return;
    };
    let wide = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
    // Kept for the whole run: the DLL may hold on to the path.
    let exe_w: &'static [u16] = Vec::leak(wide(exe.as_os_str()));
    for path in list.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let path_w = wide(std::ffi::OsStr::new(path));
        // SAFETY: a NUL-terminated path; the module stays loaded for the run.
        let module = unsafe { LoadLibraryW(path_w.as_ptr()) };
        if module.is_null() {
            tracing::warn!("host dll {path}: not loaded ({})", std::io::Error::last_os_error());
            continue;
        }
        // SAFETY: a NUL-terminated name and a loaded module.
        let Some(entry) = (unsafe { GetProcAddress(module, c"victory_on_title_mapped".as_ptr().cast()) }) else {
            tracing::warn!("host dll {path}: loaded, no victory_on_title_mapped export");
            continue;
        };
        let info = TitleInfo {
            struct_size: size_of::<TitleInfo>() as u32,
            version: 1,
            image_base: base as *mut _,
            image_size: size,
            exe_path: exe_w.as_ptr(),
        };
        // SAFETY: the export's documented signature; `info` outlives the call.
        let entry: unsafe extern "C" fn(*const TitleInfo) -> i32 = unsafe { std::mem::transmute(entry) };
        let rc = unsafe { entry(&info) };
        tracing::info!("host dll {path}: victory_on_title_mapped returned {rc}");
    }
}

/// For the crash report: what the layers know of an address an access violation named.
fn crash_address(at: usize) -> String {
    [larp_gpu::crash_address(at), larp_hle::modules::xmem::crash_address(at)]
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `LARP_TITLE_WATCHDOG=0`: the title's watchdog is told to quit. It ends
/// the process when its heartbeat has not changed for 30 one-second ticks,
/// by writing to address 0 (`+0x23cf683`, which reads as a crash); larp
/// feeds the heartbeat while a draw waits for its pipeline, but a stall
/// elsewhere (stream-in, a long driver call) still trips it. In
/// VIctory-NVIDIA every run on an RTX 5060 Laptop that ended at
/// `+0x23cf683` had stood 30 s with its frames stopped first. The flag is
/// set again every half second, as the title may clear it while it starts.
/// Off by default: with it a real hang stays a hang instead of ending.
fn quiet_title_watchdog(base: usize, hash: &blake3::Hash) {
    if !std::env::var("LARP_TITLE_WATCHDOG").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    let Some(flag) = larp_loader::watchdog_quit_flag(base, hash) else {
        eprintln!("LARP_TITLE_WATCHDOG=0: the title's watchdog is not where it is in 1.0.2.1; left alone");
        return;
    };
    eprintln!("LARP_TITLE_WATCHDOG=0: the title's 30 s watchdog is told to quit");
    let started = std::thread::Builder::new().name("larp-watchdog-off".to_owned()).spawn(move || loop {
        // SAFETY: a byte of the image's writable data (the flag the
        // watchdog reads), found by `watchdog_quit_flag`.
        let byte = unsafe { &*(flag as *const std::sync::atomic::AtomicU8) };
        byte.fetch_or(1, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(500));
    });
    if let Err(error) = started {
        eprintln!("LARP_TITLE_WATCHDOG=0: the title's watchdog could not be told to quit: {error}");
    }
}
