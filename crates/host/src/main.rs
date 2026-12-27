//! `mirai-host` — the runtime this project owns.
//!
//! Interactive startup opens the launcher before touching the game. Diagnostic runs
//! can instead load the title directly and run a bounded instruction budget.

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod audio;
mod config;
mod engine;
mod gpu;
mod interp;
mod kernel;
mod layout;
mod mem;
mod paths;
mod rebuild;
mod stream;
mod window;
mod y2r;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use engine::{Engine, Stop};
use mem::Memory;

struct Options {
    rom: PathBuf,
    rom_given: bool,
    launcher: bool,
    prepare: bool,
    lib: Option<PathBuf>,
    budget: i64,
    slice: i32,
    entry: Option<u32>,
    /// `<address>:<bytes>` — print guest memory as little-endian words, for looking at
    /// code the frontend did not take (feeding the words to `llvm-mc -disassemble`)
    dump: Option<(u32, usize)>,
    /// watch the run in a window instead of sampling it afterwards: the two screens are
    /// drawn as the title presents them, and the run lasts until the window is closed
    window: bool,
    /// whether --budget was given, so a window run can outlive the default budget
    budget_given: bool,
    /// write what the top screen's framebuffer holds to this PNG when the run ends (the
    /// bottom screen, when it has one, goes next to it with a `-bottom` suffix)
    picture: Option<PathBuf>,
    /// the config the window reads, besides the default under the user's config dir
    config: Option<PathBuf>,
}

fn usage() -> &'static str {
    "usage: mirai-host [--rom <dump>] [--lib <dll>] [--budget <instructions>] [--slice <instructions>] [--entry <hex>] [--window|--play|--headless] [--picture <png>]\n\
     \n\
     --rom      decrypted .cci/.cia/.cxi of the Japanese build (default: rom/ under the repo or beside mirai-host.exe)\n\
     --lib      library from `3dsrecomp build` (default: .build/recomp/<title>/<title>.dll in a source checkout, the user cache in a release)\n\
     --budget   guest instructions to run, 0 to only load and report (default 100000)\n\
     --slice    budget handed to the code per call, a block never spans two calls (default 10000)\n\
     --dump     <address>:<bytes>, print that guest range as words (address and bytes both hex)\n\
     --window   open the launcher (default); with diagnostic options, run directly in a window\n\
     --play     skip the launcher and play with persistent saves\n\
     --prepare  build the game library without a window (requires --rom and --lib)\n\
     --headless run directly without a window (implicit for budget, dump, picture, entry or slice)\n\
     --config   read the window and input settings from this TOML file\n\
     --picture  write the top screen's framebuffer to this PNG when the run ends"
}

/// Linux gives the main thread whatever `RLIMIT_STACK` allows, and the guest's generated code
/// needs more than the usual 8 MiB. Raising the soft limit here is what the link argument does
/// on the other platforms.
#[cfg(unix)]
fn raise_stack_limit() {
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_STACK, &mut limit) == 0 {
            let wanted = 64 << 20;
            if limit.rlim_cur < wanted {
                limit.rlim_cur = wanted.min(limit.rlim_max);
                let _ = libc::setrlimit(libc::RLIMIT_STACK, &limit);
            }
        }
    }
}

#[cfg(not(unix))]
fn raise_stack_limit() {}

fn parse() -> Result<Options, String> {
    parse_args(std::env::args().skip(1))
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut mode = None;
    let mut diagnostic = false;
    let mut options = Options {
        rom: paths::Layout::current().default_rom(),
        rom_given: false,
        launcher: false,
        prepare: false,
        lib: None,
        budget: 100_000,
        slice: 10_000,
        entry: None,
        dump: None,
        picture: None,
        window: false,
        budget_given: false,
        config: None,
    };
    while let Some(arg) = args.next() {
        diagnostic |= matches!(
            arg.as_str(),
            "--budget" | "--dump" | "--picture" | "--entry" | "--slice"
        );
        match arg.as_str() {
            "--rom" => {
                options.rom = PathBuf::from(args.next().ok_or("--rom needs a path")?);
                options.rom_given = true;
            }
            "--lib" => options.lib = Some(PathBuf::from(args.next().ok_or("--lib needs a path")?)),
            "--budget" => {
                options.budget = args
                    .next()
                    .ok_or("--budget needs a number")?
                    .parse()
                    .map_err(|_| "--budget is not a number")?;
                options.budget_given = true;
            }
            "--slice" => {
                options.slice = args
                    .next()
                    .ok_or("--slice needs a number")?
                    .parse()
                    .map_err(|_| "--slice is not a number")?
            }
            "--entry" => {
                let text = args.next().ok_or("--entry needs an address")?;
                let text = text.trim_start_matches("0x").trim_start_matches("0X");
                options.entry =
                    Some(u32::from_str_radix(text, 16).map_err(|_| "--entry is not hex")?);
            }
            "--dump" => {
                let text = args.next().ok_or("--dump needs <address>:<bytes>")?;
                let (address, bytes) = text
                    .split_once(':')
                    .ok_or("--dump wants <address>:<bytes>")?;
                let hex = |text: &str| {
                    u32::from_str_radix(text.trim_start_matches("0x").trim_start_matches("0X"), 16)
                };
                options.dump = Some((
                    hex(address).map_err(|_| "--dump address is not hex")?,
                    hex(bytes).map_err(|_| "--dump length is not hex")? as usize,
                ));
            }
            "--window" | "--headless" | "--play" => mode = Some(arg),
            "--prepare" => options.prepare = true,
            "--config" => {
                options.config = Some(PathBuf::from(args.next().ok_or("--config needs a path")?))
            }
            "--picture" => {
                options.picture = Some(PathBuf::from(args.next().ok_or("--picture needs a path")?))
            }
            "-h" | "--help" => return Err(usage().to_owned()),
            other => return Err(format!("unknown argument {other}\n\n{}", usage())),
        }
    }
    if options.prepare {
        if mode.is_some() || diagnostic || !options.rom_given || options.lib.is_none() {
            return Err(
                "Use --prepare --rom <dump> --lib <output.dll> without a play or diagnostic mode"
                    .into(),
            );
        }
        return Ok(options);
    }
    options.window = match mode.as_deref() {
        Some("--headless") => false,
        Some(_) => true,
        None => !diagnostic,
    };
    options.launcher = options.window && !diagnostic && mode.as_deref() != Some("--play");
    Ok(options)
}

fn open_library(
    layout: &paths::Layout,
    explicit: Option<&Path>,
) -> Result<(recomp_abi::Library, PathBuf), String> {
    let candidates = layout.library_candidates(explicit)?;
    for path in &candidates {
        if !path.is_file() {
            continue;
        }
        // safe: recomp-abi checks the interface version before using anything else
        let library = recomp_abi::Library::open(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        return Ok((library, path.clone()));
    }
    if explicit.is_some() {
        return Err(format!(
            "generated library not found: {}",
            candidates[0].display()
        ));
    }
    Err(layout.missing_library_message(&candidates))
}

/// `MIRAI_LOG=<level>`: hand the vendored GPU's own log to stderr. It is the only place that
/// says why a draw wrote no pixel — clipped, culled, or failed the depth, stencil or alpha test.
fn install_logger() {
    let Some(level) = std::env::var_os("MIRAI_LOG").and_then(|text| {
        match text.to_string_lossy().trim().to_ascii_lowercase().as_str() {
            "off" => None,
            "error" => Some(log::LevelFilter::Error),
            "warn" => Some(log::LevelFilter::Warn),
            "info" => Some(log::LevelFilter::Info),
            "debug" => Some(log::LevelFilter::Debug),
            _ => Some(log::LevelFilter::Trace),
        }
    }) else {
        return;
    };
    static LOGGER: Stderr = Stderr;
    /// the level the logger keeps, read by the static `Log` impl below
    static KEPT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    KEPT.store(level as usize, std::sync::atomic::Ordering::Relaxed);
    struct Level;
    impl Level {
        fn get() -> log::LevelFilter {
            match KEPT.load(std::sync::atomic::Ordering::Relaxed) {
                1 => log::LevelFilter::Error,
                2 => log::LevelFilter::Warn,
                3 => log::LevelFilter::Info,
                4 => log::LevelFilter::Debug,
                _ => log::LevelFilter::Trace,
            }
        }
    }
    struct Stderr;
    impl log::Log for Stderr {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= Level::get()
        }
        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                eprintln!("{} {}: {}", record.level(), record.target(), record.args());
            }
        }
        fn flush(&self) {}
    }
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(level);
}

fn main() -> ExitCode {
    // Keep diagnostics in the invoking shell without opening a console from Explorer.
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AttachConsole(process_id: u32) -> i32;
        }
        // SAFETY: ATTACH_PARENT_PROCESS takes no pointers. No parent console is normal.
        unsafe { AttachConsole(u32::MAX) };
    }
    install_logger();
    raise_stack_limit();
    if std::env::var_os("MIRAI_IPC_TRACE").is_some() {
        eprintln!("ipc: trace enabled");
    }
    let options = match parse() {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    match run(options) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// writes one screen's RGBA picture as a PNG, the only way a headless run shows a frame
fn save_picture(path: &Path, picture: &gpu::Picture) -> Result<(), String> {
    picture.save(path)
}

/// Headless runs start from an empty save so they never overwrite the player's progress.
fn archive_root(windowed: bool, explicit: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    if let Some(path) = explicit.filter(|path| !path.as_os_str().is_empty()) {
        return Ok(Some(path));
    }
    if !windowed {
        return Ok(None);
    }
    let dirs = directories::ProjectDirs::from("", "", "mirai-dx")
        .ok_or("cannot locate user data directory; set MIRAI_ARCHIVE_DIR")?;
    Ok(Some(
        dirs.data_local_dir()
            .join("saves")
            .join(format!("{:016X}", title_mirai::TITLE_ID)),
    ))
}

fn checked_library(
    layout: &paths::Layout,
    explicit: Option<&Path>,
) -> Result<(recomp_abi::Library, PathBuf), String> {
    let (library, path) = open_library(layout, explicit)?;
    if library.abi() != title_mirai::ABI {
        return Err(format!(
            "the library was built for interface {} but this host speaks {}",
            library.abi(),
            title_mirai::ABI
        ));
    }
    // the ABI number says the shape of Context and Host; the generation says which
    // behaviors the generated code assumes (recomp.h documents both). A host that speaks
    // the interface but not the generation would run code whose tick/svc shortcuts differ.
    if library.generation() != recomp_abi::GENERATION {
        return Err(format!(
            "the library is generation {} but this host speaks {}",
            library.generation(),
            recomp_abi::GENERATION
        ));
    }
    Ok((library, path))
}

struct Game {
    library: recomp_abi::Library,
    path: PathBuf,
    title: ctr_rom::Title,
    code: Vec<u8>,
}

impl Game {
    fn load(options: &Options) -> Result<Self, String> {
        let layout = paths::Layout::current();
        let (library, path) = checked_library(&layout, options.lib.as_deref())?;
        if !options.rom.is_file() {
            return Err(layout.missing_rom_message(&options.rom));
        }
        let title = ctr_rom::Title::load(&options.rom)
            .map_err(|e| format!("{}: {e}", options.rom.display()))?;
        if title.program_id() != title_mirai::TITLE_ID {
            return Err(format!(
                "Expected Japanese title {:016X}, found {:016X}",
                title_mirai::TITLE_ID,
                title.program_id()
            ));
        }
        let code = title
            .code()
            .map_err(|e| format!("{}: {e}", options.rom.display()))?;
        Ok(Self {
            library,
            path,
            title,
            code,
        })
    }
}

fn run(mut options: Options) -> Result<ExitCode, String> {
    if options.prepare {
        let output = options.lib.as_deref().ok_or("Missing --lib")?;
        println!("progress 0 Checking the Japanese game dump");
        rebuild::prepare(&options.rom, output)?;
        println!("progress 1 Game library ready");
        return Ok(ExitCode::SUCCESS);
    }
    loop {
        if let Some(code) = run_session(&mut options)? {
            return Ok(code);
        }
        // The previous engine (including audio, GPU, title and library) has been
        // dropped. A fresh launcher can safely replace the DLL on Windows.
        options.launcher = true;
        options.budget_given = false;
        options.entry = None;
    }
}

/// None means the player confirmed a return to the launcher, not process exit.
fn run_session(options: &mut Options) -> Result<Option<ExitCode>, String> {
    let (screens, game) = if options.window {
        let mut screens = window::Screens::open(options.config.as_deref(), options.launcher)?;
        screens.restore_game_file(options);
        let game = if options.launcher {
            let Some(game) = screens.launch(options)? else {
                return Ok(Some(ExitCode::SUCCESS));
            };
            game
        } else {
            Game::load(options)?
        };
        (Some(screens), game)
    } else {
        (None, Game::load(options)?)
    };
    let Game {
        library,
        path,
        title,
        code,
    } = game;
    println!("recomp_lib={}", path.display());
    println!("recomp_abi={}", library.abi());
    println!("recomp_generation={}", library.generation());
    println!("recomp_entry_count={}", library.entries().len());
    println!("recomp_module_count={}", library.modules().len());
    if library.entries().len() as u32 != title_mirai::ENTRY_COUNT {
        eprintln!(
            "warning: the library lists {} entry points, expected {}",
            library.entries().len(),
            title_mirai::ENTRY_COUNT
        );
    }

    // 2. the image: the ROM's exheader says where the segments go
    let title = std::sync::Arc::new(title);
    let mut memory = Memory::new();
    let image = layout::load(&mut memory, &title.exheader, &code);
    println!("{}", image.describe());
    for region in memory.regions() {
        println!(
            "  region {:<8} {:#010X}..{:#010X} {:>7} pages {}",
            region.name,
            region.base,
            region.end(),
            region.pages(),
            if region.writable { "rw" } else { "r-" }
        );
    }
    if let Some(entry) = options.entry {
        if library.lookup(entry).is_none() {
            return Err(format!("{entry:#010X} has no generated code"));
        }
    }

    if let Some((address, len)) = options.dump {
        let bytes = memory.peek(address, len);
        for (i, chunk) in bytes.chunks(4).enumerate() {
            let mut word = [0u8; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            println!(
                "{:#010X}: {:#010X}",
                address + (i * 4) as u32,
                u32::from_le_bytes(word)
            );
        }
        return Ok(Some(ExitCode::SUCCESS));
    }

    if options.budget == 0 {
        return Ok(Some(ExitCode::SUCCESS));
    }

    // 3. the run, on the main thread: SDL has to make its window and pump its events there,
    // and the binary is linked with a 64 MiB stack so the generated code has the room the
    // guest's C calls need
    let mut engine = Engine::new(memory, library);
    engine.kernel.archive_root = archive_root(
        options.window,
        std::env::var_os("MIRAI_ARCHIVE_DIR").map(PathBuf::from),
    )?;
    if let Some(root) = &engine.kernel.archive_root {
        std::fs::create_dir_all(root)
            .map_err(|error| format!("cannot create save directory {}: {error}", root.display()))?;
        eprintln!("archive: save directory {}", root.display());
    }
    // the RomFS level-3 image, the file fs:USER archive 0x3 exposes: the title parses it
    // itself, so the host only has to hand out reads of the dump
    if let Some((offset, size)) = title
        .romfs
        .as_ref()
        .map(|romfs| (romfs.image_offset, romfs.image_size))
    {
        println!(
            "romfs_image={offset:#014X}..{:#014X} {size} bytes",
            offset + size
        );
        engine.kernel.romfs = Some(kernel::RomFs::new(title.clone(), offset, size));
    }
    engine.start(&image);
    if let Some(entry) = options.entry {
        engine.ctx.r[15] = entry;
        engine.entry = entry;
    }
    // a real window, so the run can be watched instead of sampled. SDL and the GPU both want
    // the main thread, and the guest runs there too now that the stack is the binary's.
    let budget = if options.window && !options.budget_given {
        i64::MAX
    } else {
        options.budget
    };
    let slice = options.slice.max(1);
    // A guest that never hands control back stops the run without saying where. The thread that
    // drives it cannot report that itself, so a second thread watches the last place the run was
    // seen and says so when the numbers stop moving.
    let (finished, monitor) = std::sync::mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("watchdog".to_owned())
        .spawn(move || {
            let mut last = (0u64, 0u64);
            let mut quiet = 0u32;
            while matches!(monitor.recv_timeout(std::time::Duration::from_secs(5)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
                let (ticks, frames, pc, thread) = engine::PROGRESS.read();
                if (ticks, frames) == last {
                    quiet += 1;
                    eprintln!(
                        "watchdog: nothing moved for {} s — pc={pc:#010X} thread={thread:#06X} ticks={ticks} frames={frames}",
                        quiet * 5
                    );
                } else {
                    quiet = 0;
                }
                last = (ticks, frames);
            }
        })
        .map_err(|error| format!("could not start the watchdog thread: {error}"))?;
    if let Some(screens) = screens {
        engine.watch_window(screens);
    }
    let stop = engine.run(budget, slice);
    drop(finished);
    crate::kernel::report_hooks();
    if engine.return_to_launcher() {
        return Ok(None);
    }

    // 4. what happened, in facts a machine or a person can check
    if std::env::var_os("MIRAI_TRACE_TAIL").is_some() {
        for (at, lr, sp) in &engine.recent {
            eprintln!("tail: at={at:#010X} lr={lr:#010X} sp={sp:#010X}");
        }
    }
    if !engine.at_log.is_empty() {
        for (at, object, field, object_value, field_value) in &engine.at_log {
            eprintln!(
                "trace_at: at={at:#010X} r0={object:#010X} [r0]={object_value:#010X} r4={field:#010X} [r4]={field_value:#010X}"
            );
        }
    }
    if std::env::var_os("MIRAI_OBJECTS").is_some() {
        eprintln!("objects: {}", engine.kernel.describe());
    }
    if let Some(text) = std::env::var_os("MIRAI_PEEK") {
        let list = text.to_string_lossy().into_owned();
        for spec in list.split(',') {
            let Some((address, len)) = spec.split_once(':') else {
                continue;
            };
            let hex =
                |text: &str| u32::from_str_radix(text.trim_start_matches("0x"), 16).unwrap_or(0);
            let (address, len) = (hex(address), hex(len).max(4));
            let words = engine.memory.peek(address, len as usize);
            let list: Vec<String> = words
                .chunks(4)
                .enumerate()
                .map(|(i, word)| {
                    format!(
                        "[{:#010X}]={:08X}",
                        address + (i * 4) as u32,
                        u32::from_le_bytes(word.try_into().unwrap())
                    )
                })
                .collect();
            eprintln!("peek: {}", list.join(" "));
        }
    }
    if let Some(text) = std::env::var_os("MIRAI_DUMP") {
        // "<path>:0xADDR:0xLEN": raw bytes of one region, so a framebuffer can be taken apart
        // offline instead of guessed at
        let spec = text.to_string_lossy().into_owned();
        let mut parts = spec.split(':');
        let path = parts.next().unwrap_or_default().to_owned();
        let hex = |text: Option<&str>| {
            u32::from_str_radix(text.unwrap_or("0").trim_start_matches("0x"), 16).unwrap_or(0)
        };
        let (address, len) = (hex(parts.next()), hex(parts.next()));
        let bytes = engine.memory.peek(address, len as usize);
        std::fs::write(&path, &bytes).map_err(|error| format!("cannot write {path}: {error}"))?;
        eprintln!("dump: {} bytes at {address:#010X} to {path}", bytes.len());
    }
    if !engine.hot.is_empty() {
        // per (thread, containing function): the dispatch address mapped back to the entry
        // the library would start it from, so the numbers line up with the generated C
        let entries = engine.library.entries();
        let mut folded: std::collections::HashMap<(u32, u32), u64> =
            std::collections::HashMap::new();
        for (&(thread, at), &count) in &engine.hot {
            let index = entries.partition_point(|entry| entry.address <= at);
            let entry = if index == 0 {
                0
            } else {
                entries[index - 1].address
            };
            *folded.entry((thread, entry)).or_insert(0) += count;
        }
        let mut list: Vec<_> = folded.into_iter().collect();
        list.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        eprintln!("hot: {} functions, top 24 by dispatch count", list.len());
        for ((thread, entry), count) in list.iter().take(24) {
            eprintln!("hot: thread={thread:#06X} entry={entry:#010X} dispatches={count}");
        }
        // `MIRAI_HOT_FILTER=<lo>-<hi>[,<lo>-<hi>…]`: every function in those ranges, with
        // its dispatch count, so a module under suspicion is listed whole instead of by rank
        if let Some(spec) = std::env::var_os("MIRAI_HOT_FILTER") {
            let spec = spec.to_string_lossy();
            let ranges: Vec<(u32, u32)> = spec
                .split(',')
                .filter_map(|part| {
                    let (lo, hi) = part.trim().split_once('-')?;
                    let hex = |text: &str| {
                        u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
                    };
                    Some((hex(lo)?, hex(hi)?))
                })
                .collect();
            let mut selected: Vec<_> = list
                .iter()
                .filter(|((_, entry), _)| {
                    ranges.iter().any(|(lo, hi)| *lo <= *entry && *entry < *hi)
                })
                .collect();
            selected.sort_by_key(|((thread, entry), _)| (*entry, *thread));
            eprintln!(
                "hot-filter: {} functions in {} ranges",
                selected.len(),
                ranges.len()
            );
            for ((thread, entry), count) in selected {
                eprintln!(
                    "hot-filter: thread={thread:#06X} entry={entry:#010X} dispatches={count}"
                );
            }
        }
        // `MIRAI_HOT_RAW=<lo>-<hi>[,<lo>-<hi>…]`: the dispatch blocks themselves, unfoled,
        // so a module can be asked "did this block run at all, and how often"
        if let Some(spec) = std::env::var_os("MIRAI_HOT_RAW") {
            let spec = spec.to_string_lossy();
            let ranges: Vec<(u32, u32)> = spec
                .split(',')
                .filter_map(|part| {
                    let (lo, hi) = part.trim().split_once('-')?;
                    let hex = |text: &str| {
                        u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
                    };
                    Some((hex(lo)?, hex(hi)?))
                })
                .collect();
            let mut rows: Vec<(u32, u32, u64)> = engine
                .hot
                .iter()
                .filter(|&(&(_, at), _)| ranges.iter().any(|(lo, hi)| *lo <= at && at < *hi))
                .map(|(&(thread, at), &count)| (at, thread, count))
                .collect();
            rows.sort();
            eprintln!("hot-raw: {} blocks in {} ranges", rows.len(), ranges.len());
            for (at, thread, count) in rows {
                eprintln!("hot-raw: {at:#010X} thread={thread:#06X} dispatches={count}");
            }
        }
        let mut by_thread: std::collections::HashMap<u32, Vec<(u32, u64)>> =
            std::collections::HashMap::new();
        for ((thread, entry), count) in list.iter() {
            by_thread.entry(*thread).or_default().push((*entry, *count));
        }
        let mut threads: Vec<(u32, u64)> = by_thread
            .iter()
            .map(|(thread, list)| (*thread, list.iter().map(|(_, count)| count).sum()))
            .collect();
        threads.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        for (thread, total) in threads {
            let entries = &by_thread[&thread];
            let top: Vec<String> = entries
                .iter()
                .take(4)
                .map(|(entry, count)| format!("{entry:#010X}x{count}"))
                .collect();
            eprintln!(
                "hot-thread: {thread:#06X} dispatches={total} top {}",
                top.join(" ")
            );
        }
    }
    let stats = &engine.stats;
    if std::env::var_os("MIRAI_STACK_ALL").is_some() || engine.main_wait_stalled() {
        engine.dump_thread_stacks();
    }
    engine.dump_pc_hist();
    if std::env::var_os("MIRAI_STACK").is_some() {
        let sp = engine.ctx.r[13];
        let words = engine.memory.peek(sp, 0x100);
        for (i, word) in words.chunks(4).enumerate() {
            let value = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            let tag = if (0x0010_0000..0x0044_C000).contains(&value) {
                "code?"
            } else {
                ""
            };
            eprintln!("stack: [{sp:#010X}+{:#04X}] = {value:#010X} {tag}", i * 4);
        }
    }
    let waits: Vec<String> = engine
        .kernel
        .waits
        .iter()
        .map(|(thread, wait)| {
            let deadline = match wait.until {
                Some(until) => format!("until {until}"),
                None => "forever".to_string(),
            };
            let what = match wait.address {
                Some((address, value)) => {
                    format!("on addr {address:#010X} parked while signed < {value}")
                }
                None => format!(
                    "on {} all={}",
                    wait.handles
                        .iter()
                        .map(|&handle| format!(
                            "{handle:#06X}={}",
                            engine.kernel.handle_label(handle)
                        ))
                        .collect::<Vec<String>>()
                        .join(" "),
                    wait.all
                ),
            };
            let at = match engine.parked_pc(*thread) {
                Some((pc, sp)) => format!(" at pc {pc:#010X} sp {sp:#010X}"),
                None => String::new(),
            };
            format!("{thread:#06X} {what}{at} {deadline}")
        })
        .collect();
    println!(
        "run_parked={} run_ready={} run_clock_jumps={} run_waits_on_nothing={} run_waits={}",
        engine.parked_count(),
        engine.ready_count(),
        engine.clock_jumps,
        engine.kernel.waits_on_nothing,
        if waits.is_empty() {
            "-".to_string()
        } else {
            waits.join("; ")
        }
    );
    if std::env::var_os("MIRAI_HANDLE").is_some() {
        eprintln!("handles: {}", engine.kernel.describe());
    }
    // A signal handed to a thread that has not resumed yet is spent for everyone else. If one
    // of those promises is still outstanding when the machine stops, some wait may be parked on
    // an event that is signaled but can no longer be taken — say so instead of guessing.
    if !engine.kernel.claimed_events.is_empty() || !engine.kernel.deferred_events.is_empty() {
        let claimed = engine
            .kernel
            .claimed_events
            .iter()
            .map(|handle| format!("{handle:#06X}"))
            .collect::<Vec<_>>()
            .join(",");
        let deferred = engine
            .kernel
            .deferred_events
            .iter()
            .map(|(handle, events)| {
                format!(
                    "{handle:#06X}->[{}]",
                    events
                        .iter()
                        .map(|event| format!("{event:#06X}"))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        println!("run_event_claims claimed=[{claimed}] deferred=[{deferred}]");
    }
    println!(
        "run_current_thread={:#06X} run_threads={}",
        engine.kernel.current_thread,
        engine.thread_count()
    );
    println!(
        "run_frames={} run_vsync_waits={} run_audio_frames={}",
        engine.kernel.frames, engine.kernel.vsync_waits, engine.kernel.audio_interrupts
    );
    println!("run_stop={}", stop.describe());
    for (pc, code, frames) in engine.kernel.breaks.iter().take(8) {
        println!("run_break at pc {pc:#010X} r0={code:#010X} at frame {frames}");
    }
    println!("run_instructions={}", stats.instructions);
    println!("run_budget_left={}", engine.ctx.budget);
    if engine.profile {
        // `MIRAI_PROFILE`: where the wall time went. `host` is everything between the code
        // calls, `code` is the recompiled guest itself; `frame` is the emulated frames per
        // real second, which is what the window can show at best.
        let total = engine.profile_host + engine.profile_code;
        let seconds = total.as_secs_f64();
        println!(
            "run_profile host={:.2}s code={:.2}s slices={} host_per_slice={:.1}us code_ns_per_tick={:.2} fps_ceiling={:.1} svc={:.2}s svcs={}",
            engine.profile_host.as_secs_f64(),
            engine.profile_code.as_secs_f64(),
            engine.profile_slices,
            engine.profile_host.as_secs_f64() * 1e6 / engine.profile_slices.max(1) as f64,
            engine.profile_code.as_secs_f64() * 1e9 / stats.instructions.max(1) as f64,
            engine.kernel.frames as f64 / seconds.max(1e-9),
            engine.profile_svc.as_secs_f64(),
            engine.profile_svcs,
        );
        let mut top: Vec<(&u32, &std::time::Duration)> = engine.profile_svc_time.iter().collect();
        top.sort_by_key(|(_, spent)| std::cmp::Reverse(**spent));
        let mut gx: Vec<(&String, &std::time::Duration)> =
            engine.kernel.profile_gx.iter().collect();
        gx.sort_by_key(|(_, spent)| std::cmp::Reverse(**spent));
        for (kind, spent) in gx {
            println!("run_profile_gx {kind} spent={:.2}s", spent.as_secs_f64());
        }
        for (number, spent) in top.iter().take(8) {
            println!(
                "run_profile_svc svc={number:#04X} spent={:.2}s",
                spent.as_secs_f64()
            );
        }
        let mut calls: Vec<(&(String, u16), &std::time::Duration)> =
            engine.kernel.profile_services.iter().collect();
        calls.sort_by_key(|(_, spent)| std::cmp::Reverse(**spent));
        for ((name, command), spent) in calls.iter().take(8) {
            let count = engine
                .kernel
                .commands
                .get(&(name.clone(), *command))
                .copied()
                .unwrap_or(0);
            println!(
                "run_profile_service {name} {command:#06X} spent={:.2}s calls={count}",
                spent.as_secs_f64()
            );
        }
    }
    println!(
        "run_pc={:#010X} thumb={} lr={:#010X} sp={:#010X}",
        engine.ctx.r[15], engine.ctx.thumb, engine.ctx.r[14], engine.ctx.r[13]
    );
    if std::env::var_os("MIRAI_REGS").is_some() {
        let names = [
            "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12",
        ];
        let list: Vec<String> = names
            .iter()
            .enumerate()
            .map(|(i, name)| format!("{name}={:#010X}", engine.ctx.r[i]))
            .collect();
        eprintln!("regs: {}", list.join(" "));
    }
    println!(
        "run_svcs={} distinct={} lookup_misses={} interprets={} budget_exits={} stalls={}",
        stats.svcs,
        stats.svc_numbers.len(),
        stats.lookup_misses,
        stats.interprets,
        stats.budget_exits,
        stats.stalls
    );
    if !stats.svc_numbers.is_empty() {
        let mut numbers: Vec<_> = stats.svc_numbers.iter().collect();
        numbers.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
        let list: Vec<String> = numbers
            .iter()
            .take(12)
            .map(|(number, count)| format!("{number:#04X}x{count}"))
            .collect();
        println!("run_svc_numbers={}", list.join(" "));
    }
    for (pc, number) in &stats.first_svcs {
        println!("  first svc {number:#04X} at pc {pc:#010X}");
    }
    for address in &stats.first_lookup_misses {
        println!("  first lookup miss {address:#010X}");
    }
    for (address, opcode) in &stats.first_interprets {
        println!("  first interpret {address:#010X} opcode {opcode:#010X}");
    }
    let memory_stats = &engine.memory.stats;
    println!(
        "mem_unmapped_reads={} mem_unmapped_writes={} mem_readonly_writes={}",
        memory_stats.reads_unmapped, memory_stats.writes_unmapped, memory_stats.writes_readonly
    );
    for (pc, address) in memory_stats.first_read_misses.iter().take(4) {
        println!("  first unmapped read {address:#010X} from pc {pc:#010X}");
    }
    for (pc, address) in memory_stats.first_write_misses.iter().take(4) {
        println!("  first unmapped write {address:#010X} from pc {pc:#010X}");
    }
    for (pc, address) in memory_stats.first_readonly_writes.iter().take(4) {
        println!("  first read-only write {address:#010X} from pc {pc:#010X}");
    }

    // service commands the title asked for, most frequent first
    let mut commands: Vec<_> = engine.kernel.commands.iter().collect();
    commands.sort_by(|a, b| b.1.cmp(a.1));
    println!("service_commands={}", commands.len());
    for ((name, command), count) in commands.iter().take(16) {
        println!("  {name} {command:#06X} x{count}");
    }
    let mut unimplemented: Vec<_> = engine.kernel.unimplemented.iter().collect();
    unimplemented.sort_by(|a, b| b.1.cmp(a.1));
    if unimplemented.is_empty() {
        println!("unimplemented_svcs=0");
    } else {
        let list: Vec<String> = unimplemented
            .iter()
            .map(|(number, count)| format!("{number:#04X}x{count}"))
            .collect();
        println!("unimplemented_svcs={}", list.join(" "));
    }

    // what the GPU did with the title's command lists, and the picture a frame left behind
    {
        let gpu = &engine.kernel.gpu;
        println!(
            "gpu_command_lists={} gpu_buffer_swaps={} gpu_rejected_registers={}",
            gpu.command_lists, gpu.buffer_swaps, gpu.rejected_registers
        );
        println!(
            "gpu_draws={} gpu_vertices={}",
            gpu.draw_calls(),
            gpu.vertices_drawn()
        );
        if !gpu.commands.is_empty() {
            let list: Vec<String> = gpu
                .commands
                .iter()
                .map(|(name, count)| format!("{name}x{count}"))
                .collect();
            println!("gpu_commands={}", list.join(" "));
        }
        for screen in 0..2 {
            if let Some(picture) = gpu.picture(&engine.memory, screen) {
                println!(
                    "gpu_screen{screen}={}x{} format {:?} at {:#010X}",
                    picture.width,
                    picture.height,
                    gpu.framebuffer_format(screen),
                    picture.address
                );
            }
        }
    }
    if let Some(path) = options.picture.as_deref() {
        if let Some(picture) = engine.kernel.gpu.picture(&engine.memory, 0) {
            save_picture(path, &picture)?;
            println!("picture={}", path.display());
        } else {
            eprintln!("--picture: the top screen has no framebuffer yet, nothing written");
        }
        let bottom = path.with_file_name(format!(
            "{}-bottom.png",
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "screen".to_owned())
        ));
        if let Some(picture) = engine.kernel.gpu.picture(&engine.memory, 1) {
            save_picture(&bottom, &picture)?;
            println!("picture={}", bottom.display());
        }
    }

    let clean = match &stop {
        Stop::Budget | Stop::WindowClosed | Stop::Returned | Stop::Interpret(..) | Stop::Unwind => {
            true
        }
        Stop::Stalled | Stop::Unexpected(_) => false,
    };
    Ok(Some(if clean {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    }))
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn prepare_requires_explicit_paths_and_never_opens_a_window() {
        let parse = |args: &str| parse_args(args.split_whitespace().map(str::to_owned));
        let options = parse("--prepare --rom game.cci --lib build/game.dll").unwrap();
        assert!(options.prepare && !options.window && !options.launcher);
        assert!(parse("--prepare --rom game.cci").is_err());
        assert!(parse("--prepare --lib game.dll").is_err());
        assert!(parse("--prepare --rom game.cci --lib game.dll --play").is_err());
    }

    #[test]
    fn startup_modes_preserve_scripted_runs() {
        for (args, expected) in [
            ("", (true, true)),
            ("--window", (true, true)),
            ("--config local.toml --rom test.cci", (true, true)),
            ("--play", (true, false)),
            ("--headless", (false, false)),
            ("--budget 0", (false, false)),
            ("--picture frame.png", (false, false)),
            ("--window --budget 1000", (true, false)),
        ] {
            let options = parse_args(args.split_whitespace().map(str::to_owned)).unwrap();
            assert_eq!((options.window, options.launcher), expected, "{args}");
        }
    }
}
