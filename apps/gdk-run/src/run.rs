use std::path::Path;

#[cfg(windows)]
use anyhow::Context;
use anyhow::Result;

use crate::{Console, Unimplemented};

#[cfg(any(windows, test))]
const SKIP_CPU_CHECK_ENV: &str = "MACBOX_SKIP_CPU_CHECK";

#[cfg(any(windows, test))]
fn skip_cpu_check(value: Option<&str>) -> bool {
    value == Some("1")
}

#[cfg(any(windows, test))]
fn check_cpu_features_with(has_avx2: bool, skip_env: Option<&str>) -> Result<()> {
    if has_avx2 || skip_cpu_check(skip_env) {
        return Ok(());
    }
    anyhow::bail!(
        "this CPU does not support AVX2, which Xbox Series titles require; \
         set {SKIP_CPU_CHECK_ENV}=1 to bypass this check (for example under CPU emulation such as Intel SDE)"
    );
}

/// Pre-flight check before executing title code: Xbox Series binaries are
/// compiled for Zen 2 and require AVX2.
#[cfg(windows)]
fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    let skip = std::env::var(SKIP_CPU_CHECK_ENV).ok();
    check_cpu_features_with(has_avx2, skip.as_deref())
}

#[cfg(windows)]
pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
) -> Result<u32> {
    use std::sync::Arc;
    use gdk_hle::{HleResolver, HostPolicy};
    use gdk_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    if execute {
        check_cpu_features()?;
    }
    // A title that relaunched itself: the old process must be gone first.
    gdk_hle::modules::lifecycle::wait_for_previous();
    if execute {
        // Before the host's own memory (the image read below, the GPU
        // device, the caches) takes the space the title's 32-bit memory needs.
        // macOS port: off under Rosetta unless MACBOX_LOW_GUARDS=1. With the guards in
        // place, a later address-limited allocation has made Wine search for free space
        // for minutes while it held its virtual-memory lock (three stalled runs on
        //); the start-up failure the guards fix on
        // Windows has not been seen here.
        let low_guards = match std::env::var("MACBOX_LOW_GUARDS").as_deref() {
            Ok("1") => true,
            Ok("0") => false,
            _ => !gdk_gpu::wine_darwin(),
        };
        if low_guards {
            gdk_hle::modules::xmem::low_guards::install();
        }
    }
    let cfg = gdk_core::Config::load()?;
    // Before the import registry is first used: it holds the module only
    // when the host's FidelityFX serves.
    gdk_hle::modules::fidelityfx::use_host_dir(cfg.fidelityfx_dir.as_deref());
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let prepared = gdk_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    println!("build          {hash}");
    if gdk_gpu::native_arm64_wine() {
        println!("wine host      native arm64");
    }
    // Rosetta cannot resume masked vector stores when they fault partway.
    let masked = gdk_loader::masked::masked_stores(&prepared.info, &original);
    println!("masked stores  {}", gdk_loader::masked::summary(&masked));
    // Under Rosetta, tracking is off unless asked for, and the stores it
    // cannot resume are patched when it is on (`gdk_gpu::fault_tracking`).
    println!(
        "fault tracking {}",
        if gdk_gpu::fault_tracking() {
            "on"
        } else if gdk_gpu::rosetta() {
            "off (title memory copied whole; MACBOX_FAULT_TRACKING=1 turns it on, which also patches masked stores Rosetta cannot resume)"
        } else {
            "off (title memory copied whole)"
        }
    );
    let needs_patch = gdk_gpu::stores_need_patching();
    let requested = std::env::var("MACBOX_PATCH_MASKED").ok();
    let patching = gdk_loader::masked::choice(requested, needs_patch);
    let original = patching.is_some().then_some(original);

    let images = cfg.cache_subdir("images")?;
    gdk_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let image = gdk_loader::load(&prepared, &images)?;
    drop(prepared);
    gdk_hle::runtime::set_main_image(image.base());
    gdk_hle::runtime::set_image_path(image.base(), exe);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    // clwb faults under Rosetta, an exception per write-back loop.
    // `MACBOX_NOP_CLWB=0` turns it off and `1` turns it on elsewhere.
    #[cfg(windows)]
    if match std::env::var("MACBOX_NOP_CLWB").ok().as_deref() {
        Some("0") => false,
        Some("1") => true,
        _ => gdk_gpu::rosetta(),
    } {
        println!(
            "clwb loops     {} made NOPs",
            gdk_loader::nop_clwb_loops(image.base() as u64, image.info())
        );
    } else {
        println!("clwb loops     left as they are");
    }
    // `clzero` is AMD-only (absent on Rosetta and Intel CPUs): translate standard
    // 64-byte clearing loops into ordinary stores before title threads start.
    // `MACBOX_TRANSLATE_CLZERO=0` leaves them to the exception handler.
    #[cfg(windows)]
    if match std::env::var("MACBOX_TRANSLATE_CLZERO").ok().as_deref() {
        Some("0") => false,
        Some("1") => true,
        _ => !gdk_loader::host_supports_clzero(),
    } {
        println!(
            "clzero loops   {} translated",
            gdk_loader::translate_clear_loops_in_image(image.base(), image.info())
        );
    } else {
        println!("clzero loops   left as they are");
    }
    // Masked stores redone as plain stores Rosetta can resume, so fault
    // tracking (`MACBOX_FAULT_TRACKING=1`) can run under Rosetta.
    if let (Some(which), Some(original)) = (patching.as_deref(), original) {
        let wanted = gdk_loader::masked::wanted_from(Some(which));
        let n =
            gdk_loader::masked::patch(image.base() as u64, image.info(), &original, &wanted);
        println!("masked stores  {n} patched to plain stores");
    }
    // Optional 256-bit store splitting from an offline RVA list
    // (`cargo xtask wide-stores`): Rosetta cannot resume a 256-bit store
    // that faults in its second page.
    #[cfg(windows)]
    if let Some(list) = std::env::var_os("MACBOX_PATCH_WIDE").filter(|v| !v.is_empty() && v != "0")
    {
        let (n, refused) =
            gdk_loader::wide::patch(image.base() as u64, std::path::Path::new(&list));
        println!("wide stores    {n} split into 128-bit halves ({refused} refused)");
    }
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    // A missing or unreadable manifest leaves id 0 and no storage quota.
    // Report it explicitly: an otherwise successful image load can still
    // trigger a title assertion when its identity or storage is unavailable.
    let manifest_path = title_dir.join("MicrosoftGame.config");
    let manifest = match std::fs::read_to_string(&manifest_path) {
        Ok(manifest) => manifest,
        Err(error) => {
            tracing::warn!(
                path = %manifest_path.display(),
                %error,
                "title manifest unavailable; title id and storage quota will default to zero"
            );
            String::new()
        }
    };
    let title = gdk_hle::runtime::Title::from_manifest(&manifest);
    if !manifest.is_empty() && title.id == 0 {
        tracing::warn!(
            path = %manifest_path.display(),
            "title manifest has no valid nonzero TitleId; title metadata may be incomplete"
        );
    }
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    gdk_hle::modules::files::mount_at('G', title_dir);
    if let Some(overlay) = std::env::var_os("MACBOX_PACKAGE_OVERLAY").filter(|v| !v.is_empty()) {
        let overlay = std::path::Path::new(&overlay);
        gdk_hle::modules::files::mount_overlay('G', overlay);
        println!("package overlay {}", overlay.display());
    }
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    gdk_hle::modules::files::mount_at('T', &temp);
    gdk_hle::runtime::set_title(gdk_hle::runtime::Title { storage, ..title });
    gdk_hle::console::set(match console {
        Console::SeriesX => gdk_hle::console::Console::SeriesX,
        Console::SeriesS => gdk_hle::console::Console::SeriesS,
    });
    println!("console        {}", gdk_hle::console::current().name());
    let dlls = gdk_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        gdk_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
        gdk_gpu::pipeline::note_title_dll(name, dll.base(), dll.info().size_of_image as usize);
    }
    // The title's own DLLs store into tracked memory too (a video decoder's
    // planes): their masked stores need the same rewrite as the
    // executable's, or Rosetta stalls the thread at the first one that
    // faults partway and leaves its frame half written. RVAs named in
    // `MACBOX_PATCH_MASKED` are the executable's; the DLLs take every
    // masked store their scan finds.
    if patching.is_some() {
        let wanted = gdk_loader::masked::Wanted { all: true, rvas: Vec::new() };
        for (name, dll) in &dlls {
            let Ok(file) = std::fs::read(title_dir.join(name)) else { continue };
            let found = gdk_loader::masked::masked_stores(dll.info(), &file);
            if found.is_empty() {
                continue;
            }
            let n = gdk_loader::masked::patch(dll.base() as u64, dll.info(), &file, &wanted);
            println!("masked stores  {name}: {n} of {} patched to plain stores", found.len());
        }
    }
    let imported: Vec<&str> = image
        .info()
        .imports
        .iter()
        .map(|m| m.dll.as_str())
        .collect();
    let mapped: Vec<&str> = dlls.iter().map(|(name, _)| name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &wanted);
    if !absent.is_empty() {
        let message = format!(
            "{} not in {}, and neither the host nor MacBox provides {}: the package is \
             incomplete; copy every file of the package next to the executable",
            absent.join(", "),
            title_dir.display(),
            if absent.len() == 1 { "it" } else { "them" },
        );
        println!("missing dlls   {message}");
        // None of their imports can be bound, so the title stops at its first
        // call into one with nothing saying why. Stubs only if asked for.
        if execute && matches!(unimplemented, Unimplemented::Trap) {
            anyhow::bail!(
                "the title's own DLLs are missing: {message} (`--unimplemented zero` runs it anyway)"
            );
        }
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    struct BvhHookResolver<'a, R>(&'a R);
    impl<R: gdk_loader::ImportResolver> gdk_loader::ImportResolver for BvhHookResolver<'_, R> {
        fn resolve(&self, dll: &str, symbol: &gdk_pe::ImportSymbol) -> gdk_loader::Resolution {
            let res = self.0.resolve(dll, symbol);
            if dll.eq_ignore_ascii_case("XboxBvhBuilder.dll")
                && let gdk_loader::Resolution::Found {
                    address: orig,
                    provenance: gdk_loader::Provenance::Title,
                } = res
                && let gdk_pe::ImportSymbol::Name { name, .. } = symbol
                && let Some(hook) = gdk_gpu::hook_bvh_builder_symbol(name, orig)
            {
                return gdk_loader::Resolution::Found {
                    address: hook,
                    provenance: gdk_loader::Provenance::Hle,
                };
            }
            res
        }
    }

    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    let with_hooks = BvhHookResolver(&with_dlls);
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
    show(&exe_name, image.bind_imports(&with_hooks, policy)?);
    crate::title_hooks::install(
        &hash,
        image.base(),
        image.info().size_of_image as usize,
        matches!(console, Console::SeriesS),
        execute,
    );
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(0);
    }
    gdk_loader::report_crashes();
    gdk_loader::on_fatal_exit(gdk_gpu::shutdown);
    install_console_ctrl_shutdown();
    gdk_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    gdk_hle::runtime::use_console_timers();
    // Before the title runs: `MACBOX_MUTE=1` silences its audio output.
    gdk_hle::modules::audio::mute::start();
    #[cfg(feature = "diagnostics")]
    diagnostics(&image, &cfg);
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    gdk_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // macOS port: a sampling profile of the process's threads
    // (gdk_gpu::profile); off unless MACBOX_PROFILE names a file.
    let titled = std::iter::once((exe_name.as_ref(), image.base(), image.info().size_of_image as usize)).chain(
        dlls.iter().map(|(name, dll)| (name.as_str(), dll.base(), dll.info().size_of_image as usize)),
    );
    if let Some(line) = gdk_gpu::profile::start(titled) {
        println!("profile        {line}");
    }
    // Optional ScriptHook VI hosted startup. The title is mapped and imports are
    // bound, but its first instruction has not run yet.
    load_shvi_core(image.base(), image.info().size_of_image as u64, exe);
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls)? };
    let joined = main.join();
    gdk_gpu::shutdown();
    let code = joined.map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    println!("title exited with {code}");
    Ok(code)
}

/// Explicitly opt in to the ScriptHook VI hosted-start ABI used by Chiev VI.
///
/// The core stays in <title>/shvi, not in a MacBox-wide mods directory. This
/// path is deliberately fixed and disabled by default: untrusted DLLs must
/// never be discovered and executed just because a game folder contains them.
/// Failure to load a mod must not prevent the title from starting.
#[cfg(windows)]
fn load_shvi_core(base: usize, size: u64, exe: &Path) {
    if !matches!(std::env::var("MACBOX_SHVI").as_deref(), Ok("1")) {
        return;
    }

    use std::os::windows::ffi::OsStrExt;

    #[repr(C)]
    struct TitleInfo {
        struct_size: u32,
        version: u32,
        image_base: *mut core::ffi::c_void,
        image_size: u64,
        exe_path: *const u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut core::ffi::c_void;
        fn GetProcAddress(module: *mut core::ffi::c_void, name: *const u8) -> *mut core::ffi::c_void;
        fn SetEnvironmentVariableW(name: *const u16, value: *const u16) -> i32;
    }

    let core = exe.parent().unwrap_or(Path::new(".")).join("shvi/shvi_core.dll");
    if !core.is_file() {
        eprintln!("MacBox ScriptHook VI: {} is missing; starting title without mods", core.display());
        return;
    }

    // Wine receives Windows paths here. Canonical paths avoid depending on the
    // runner's working directory when the core locates <title>/shvi.
    let core = match core.canonicalize() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("MacBox ScriptHook VI: cannot resolve core DLL path: {error}");
            return;
        }
    };
    let exe_path = match exe.canonicalize() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("MacBox ScriptHook VI: cannot resolve title path: {error}");
            return;
        }
    };
    let wide = |path: &std::ffi::OsStr| -> Vec<u16> {
        path.encode_wide().chain(Some(0)).collect()
    };

    // The Chiev VI DLL also supports an autonomous larp mods-folder watcher.
    // Disable that watcher so only this explicit, once-per-launch hosted call
    // can start it. Windows environment APIs are used in the Wine host process.
    let no_mods_start: Vec<u16> = "SHVI_NO_MODS_START\0".encode_utf16().collect();
    let enabled: Vec<u16> = "1\0".encode_utf16().collect();
    // SAFETY: two NUL-terminated UTF-16 strings.
    if unsafe { SetEnvironmentVariableW(no_mods_start.as_ptr(), enabled.as_ptr()) } == 0 {
        eprintln!(
            "MacBox ScriptHook VI: cannot disable the standalone DLL watcher: {}; skipping mod",
            std::io::Error::last_os_error()
        );
        return;
    }

    let core_w = wide(core.as_os_str());
    // SAFETY: absolute, NUL-terminated Windows path. Deliberately retain the
    // DLL until process exit: the core installs callbacks and background work.
    let module = unsafe { LoadLibraryW(core_w.as_ptr()) };
    if module.is_null() {
        eprintln!(
            "MacBox ScriptHook VI: failed to load {}: {}; starting title without mods",
            core.display(),
            std::io::Error::last_os_error()
        );
        return;
    }

    // The core reads the current fiber inline from `gs:[0x20]`, which on
    // Wine for macOS is not the thread's: its first script would switch to a
    // fiber that is not there. Nothing of it runs until the call below.
    // SAFETY: the module is loaded, and none of its threads runs that code.
    match unsafe { gdk_loader::redirect_fiber_reads(module as usize) } {
        Ok(0) => {}
        Ok(patched) => eprintln!("MacBox ScriptHook VI: redirected {patched} current-fiber read(s)"),
        Err(error) => {
            eprintln!("MacBox ScriptHook VI: cannot redirect its fiber reads ({error:#}); starting title without mods");
            return;
        }
    }

    // Its overlay finds the D3D12 and DXGI code it draws with by creating
    // a device on the WARP adapter, which D3DMetal does not offer.
    match provide_warp_adapter() {
        Ok(()) => {}
        Err(error) => eprintln!("MacBox ScriptHook VI: no stand-in WARP adapter ({error}); its menu will not draw"),
    }

    // ScriptHook VI's documented VIctory-compatible hosted-start ABI.
    // SAFETY: the module remains loaded and the exported name is terminated.
    let export = unsafe {
        GetProcAddress(module, b"victory_on_title_mapped\0".as_ptr())
    };
    if export.is_null() {
        eprintln!(
            "MacBox ScriptHook VI: {} has no victory_on_title_mapped export; starting title",
            core.display()
        );
        return;
    }

    let exe_w = wide(exe_path.as_os_str());
    let info = TitleInfo {
        struct_size: std::mem::size_of::<TitleInfo>() as u32,
        version: 1,
        image_base: base as *mut core::ffi::c_void,
        image_size: size,
        exe_path: exe_w.as_ptr(),
    };
    // SAFETY: ScriptHook VI ABI v1 accepts a TitleInfo pointer and copies the
    // executable path during this synchronous call.
    let start: unsafe extern "C" fn(*const TitleInfo) -> i32 =
        unsafe { std::mem::transmute(export) };
    let code = unsafe { start(&info) };
    if code == 0 {
        println!("MacBox ScriptHook VI: hosted startup accepted ({})", core.display());
    } else {
        eprintln!(
            "MacBox ScriptHook VI: hosted startup refused with code {code}; title will still run"
        );
    }
}

/// Makes `IDXGIFactory4::EnumWarpAdapter`, which D3DMetal answers with
/// `DXGI_ERROR_UNSUPPORTED`, yield the first hardware adapter instead. The
/// method's slot is shared by every factory of the process, so factories
/// created later, by anyone, answer the same way. Nothing else changes.
#[cfg(windows)]
fn provide_warp_adapter() -> Result<(), String> {
    use std::ffi::c_void;

    type Raw = *mut c_void;
    type QueryInterface = unsafe extern "system" fn(Raw, *const [u8; 16], *mut Raw) -> i32;
    type Release = unsafe extern "system" fn(Raw) -> u32;
    type EnumAdapters1 = unsafe extern "system" fn(Raw, u32, *mut Raw) -> i32;
    type EnumWarpAdapter = unsafe extern "system" fn(Raw, *const [u8; 16], *mut Raw) -> i32;
    // Vtable slots, counted from IUnknown: IDXGIFactory1::EnumAdapters1 and
    // IDXGIFactory4::EnumWarpAdapter.
    const ENUM_ADAPTERS1: usize = 12;
    const ENUM_WARP_ADAPTER: usize = 27;
    // IID_IDXGIFactory4: 1bc6ea02-ef36-464f-bf0c-21ca39e5168a.
    const IID_FACTORY4: [u8; 16] = [
        0x02, 0xea, 0xc6, 0x1b, 0x36, 0xef, 0x4f, 0x46, 0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a,
    ];
    const PAGE_READWRITE: u32 = 0x04;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> Raw;
        fn GetProcAddress(module: Raw, name: *const u8) -> Raw;
        fn VirtualProtect(at: Raw, size: usize, protect: u32, old: *mut u32) -> i32;
    }

    /// The vtable entry `slot` of the COM object `this`.
    unsafe fn method(this: Raw, slot: usize) -> *mut usize {
        // SAFETY: (caller) `this` is a COM object with at least `slot + 1` methods.
        unsafe { (*(this as *const *mut usize)).add(slot) }
    }

    unsafe extern "system" fn first_adapter(this: Raw, riid: *const [u8; 16], out: *mut Raw) -> i32 {
        // SAFETY: `this` is a DXGI factory (this is one of its methods), so
        // EnumAdapters1 is in its table; the adapter is released after the
        // query took its own reference for the caller.
        unsafe {
            let mut adapter: Raw = std::ptr::null_mut();
            let enum1: EnumAdapters1 = std::mem::transmute(*method(this, ENUM_ADAPTERS1));
            let hr = enum1(this, 0, &mut adapter);
            if hr < 0 {
                return hr;
            }
            let query: QueryInterface = std::mem::transmute(*method(adapter, 0));
            let hr = query(adapter, riid, out);
            let release: Release = std::mem::transmute(*method(adapter, 2));
            release(adapter);
            hr
        }
    }

    let dxgi: Vec<u16> = "dxgi.dll\0".encode_utf16().collect();
    // SAFETY: a NUL-terminated name; the library stays loaded for good.
    let module = unsafe { LoadLibraryW(dxgi.as_ptr()) };
    if module.is_null() {
        return Err("dxgi.dll did not load".into());
    }
    // SAFETY: the export's documented signature.
    let create = unsafe { GetProcAddress(module, c"CreateDXGIFactory1".as_ptr().cast()) };
    if create.is_null() {
        return Err("dxgi.dll has no CreateDXGIFactory1".into());
    }
    let create: unsafe extern "system" fn(*const [u8; 16], *mut Raw) -> i32 =
        unsafe { std::mem::transmute(create) };
    let mut factory: Raw = std::ptr::null_mut();
    // SAFETY: as documented; a factory comes back on success.
    let hr = unsafe { create(&IID_FACTORY4, &mut factory) };
    if hr < 0 || factory.is_null() {
        return Err(format!("CreateDXGIFactory1(IDXGIFactory4) failed: {hr:#010x}"));
    }
    // SAFETY: an IDXGIFactory4 has EnumWarpAdapter at its slot. Before
    // writing it, the current method is asked: a WARP adapter that is there
    // is kept.
    let result = unsafe {
        let slot = method(factory, ENUM_WARP_ADAPTER);
        let current: EnumWarpAdapter = std::mem::transmute(*slot);
        let mut adapter: Raw = std::ptr::null_mut();
        // IID_IDXGIAdapter: 2411e7e1-12ac-4ccf-bd14-9798e8534dc0.
        let iid_adapter = [
            0xe1, 0xe7, 0x11, 0x24, 0xac, 0x12, 0xcf, 0x4c, 0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0,
        ];
        if current(factory, &iid_adapter, &mut adapter) >= 0 && !adapter.is_null() {
            let release: Release = std::mem::transmute(*method(adapter, 2));
            release(adapter);
            Ok(())
        } else {
            let mut old = 0;
            if VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut old) == 0 {
                Err(format!("VirtualProtect failed: {}", std::io::Error::last_os_error()))
            } else {
                *slot = first_adapter as usize;
                VirtualProtect(slot.cast(), 8, old, &mut old);
                eprintln!("MacBox ScriptHook VI: EnumWarpAdapter now yields the first adapter");
                Ok(())
            }
        }
    };
    // SAFETY: our reference to the factory.
    unsafe {
        let release: Release = std::mem::transmute(*method(factory, 2));
        release(factory);
    }
    result
}

#[cfg(windows)]
fn install_console_ctrl_shutdown() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }
    unsafe extern "system" fn on_ctrl(_ctrl_type: u32) -> i32 {
        gdk_gpu::shutdown();
        0
    }
    // SAFETY: registers a process-wide console control handler that runs
    // idempotent GPU teardown and returns FALSE (0) to let default exit proceed.
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(on_ctrl), 1);
    }
}

/// The debugging aids (README): scheduled stack dumps, watched values and
/// memory saved on a crash.
#[cfg(all(windows, feature = "diagnostics"))]
fn diagnostics(image: &gdk_loader::LoadedImage, cfg: &gdk_core::Config) {
    gdk_loader::dump_stacks_on_schedule();
    gdk_hle::modules::audio::capture::start();
    watch(image.base(), image.info().size_of_image as usize);
    poke(image.base(), image.info().size_of_image as usize);
    // Debugging aid: `MACBOX_CRASH_SAVE=<rva>:<len>,...` (hex) writes those
    // title ranges to `crash-<rva>.bin` in the cache dir on a crash.
    let size = image.info().size_of_image as usize;
    let ranges = std::env::var("MACBOX_CRASH_SAVE").unwrap_or_default();
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    gdk_loader::save_on_crash(
        ranges
            .split(',')
            .filter_map(|r| r.split_once(':'))
            .filter_map(|(rva, len)| Some((hex(rva)?, hex(len)?)))
            .filter(|&(rva, len)| rva.checked_add(len).is_some_and(|end| end <= size))
            .map(|(rva, len)| {
                let file = cfg.cache_dir.join(format!("crash-{rva:x}.bin"));
                (image.base() + rva, len, file)
            })
            .collect(),
    );
}

/// Debugging aid: `MACBOX_WATCH=<rva>,...` (hex) logs the u32 at each
/// title+rva whenever it changes, polled every 5 ms (an engine's state, say).
#[cfg(all(windows, feature = "diagnostics"))]
fn watch(base: usize, size: usize) {
    let Ok(list) = std::env::var("MACBOX_WATCH") else {
        return;
    };
    let rvas: Vec<usize> = list
        .split(',')
        .filter_map(|r| usize::from_str_radix(r.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&rva| rva + 4 <= size)
        .collect();
    std::thread::spawn(move || {
        let mut seen = vec![None; rvas.len()];
        loop {
            for (&rva, seen) in rvas.iter().zip(&mut seen) {
                // SAFETY: four bytes inside the mapped image, checked above.
                let value = unsafe { ((base + rva) as *const u32).read_volatile() };
                if *seen != Some(value) {
                    eprintln!("MacBox: title+{rva:#x} = {value:#x}");
                    *seen = Some(value);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
}

/// Debugging aid: `MACBOX_POKE=<rva>:<byte>,...` (hex) writes the byte at
/// each title+rva twice a second. A title that ends itself when its main
/// loop has not ticked for a while (a console title: 30 s) runs on
/// through slower frames with its tick flag poked. The address must be
/// writable title data.
#[cfg(all(windows, feature = "diagnostics"))]
fn poke(base: usize, size: usize) {
    let Ok(list) = std::env::var("MACBOX_POKE") else {
        return;
    };
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let pokes: Vec<(usize, u8)> = list
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(rva, byte)| Some((hex(rva)?, u8::try_from(hex(byte)?).ok()?)))
        .filter(|&(rva, _)| rva < size)
        .collect();
    std::thread::spawn(move || {
        loop {
            for &(rva, byte) in &pokes {
                // SAFETY: a byte inside the mapped image, checked above.
                unsafe { ((base + rva) as *mut u8).write_volatile(byte) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// DLLs the host or our runtime provide are never taken from the title.
#[cfg(windows)]
fn title_dll(host: &gdk_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !gdk_hle::registry().iter().any(|m| m.serves(dll))
}

/// The DLLs among `imported` (the main image's static imports) that must
/// come from the title's folder (`wanted`) but were not mapped from it:
/// none of their imports can be bound. Each named once, case ignored.
#[cfg(any(windows, test))]
fn absent_title_dlls(
    imported: &[&str],
    mapped: &[&str],
    wanted: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let known = |list: &[&str]| list.iter().any(|m| m.eq_ignore_ascii_case(dll));
        if wanted(dll) && !known(mapped) && !absent.iter().any(|a| a.eq_ignore_ascii_case(dll)) {
            absent.push(dll.to_owned());
        }
    }
    absent
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. a console title's upscaler behind its FidelityFX loader.
#[cfg(windows)]
struct LateDlls {
    host: gdk_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: gdk_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, gdk_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, gdk_loader::BindReport),
    ) -> Result<Option<usize>> {
        use gdk_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = gdk_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = gdk_hle::HleResolver::new(self.host.clone());
                let old = gdk_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = gdk_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                    gdk_gpu::pipeline::note_title_dll(
                        name,
                        dll.base(),
                        dll.info().size_of_image as usize,
                    );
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
#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

#[cfg(windows)]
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
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

#[cfg(test)]
mod absent_tests {
    use super::absent_title_dlls;

    #[test]
    fn title_dlls_missing_from_the_folder_are_named_once() {
        // The host provides kernel32, our runtime d3d12_xs; the rest are the
        // title's own (: the four DLLs beside the executable missing).
        let wanted = |dll: &str| {
            !["KERNEL32.dll", "d3d12_xs.dll"]
                .iter()
                .any(|h| h.eq_ignore_ascii_case(dll))
        };
        let imported = [
            "KERNEL32.dll",
            "d3d12_xs.dll",
            "TitleHelperA.dll",
            "MSVCP140.dll",
            "TitleHelperB.dll",
            "titlehelpera.dll",
        ];
        let mapped = ["msvcp140.dll"];
        assert_eq!(
            absent_title_dlls(&imported, &mapped, &wanted),
            ["TitleHelperA.dll", "TitleHelperB.dll"]
        );
    }

    #[test]
    fn a_complete_package_has_nothing_absent() {
        let wanted = |dll: &str| dll.starts_with("Title");
        assert!(absent_title_dlls(&["Title.dll", "Host.dll"], &["TITLE.DLL"], &wanted).is_empty());
        assert!(absent_title_dlls(&[], &[], &wanted).is_empty());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::{Arc, Mutex};

    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(super::LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (theirs, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                theirs.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn cpu_feature_check_matches_host() {
        let skip = std::env::var(super::SKIP_CPU_CHECK_ENV).ok();
        #[cfg(target_arch = "x86_64")]
        let expected_ok =
            std::arch::is_x86_feature_detected!("avx2") || skip.as_deref() == Some("1");
        #[cfg(not(target_arch = "x86_64"))]
        let expected_ok = true;
        assert_eq!(super::check_cpu_features().is_ok(), expected_ok);
    }
}

#[cfg(test)]
mod cpu_check_tests {
    use super::{SKIP_CPU_CHECK_ENV, check_cpu_features_with};

    #[test]
    fn avx2_present_passes() {
        assert!(check_cpu_features_with(true, None).is_ok());
        assert!(check_cpu_features_with(true, Some("0")).is_ok());
        assert!(check_cpu_features_with(true, Some("1")).is_ok());
    }

    #[test]
    fn avx2_missing_fails_with_clear_error() {
        for skip in [None, Some(""), Some("0"), Some("true")] {
            let err = check_cpu_features_with(false, skip).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AVX2"), "unexpected error: {msg}");
            assert!(msg.contains("Xbox Series"), "unexpected error: {msg}");
            assert!(msg.contains(SKIP_CPU_CHECK_ENV), "unexpected error: {msg}");
        }
    }

    #[test]
    fn skip_env_var_bypasses_missing_avx2() {
        assert!(check_cpu_features_with(false, Some("1")).is_ok());
    }
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: Unimplemented, _: bool, _: bool, _: Console) -> Result<u32> {
    anyhow::bail!("running titles requires Windows")
}
