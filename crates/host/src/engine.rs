//! The host side of the `recomp.h` contract: one `Context`, nine callbacks, and the
//! loop that hands control to generated code until the budget runs out or the code
//! hands it back.
//!
//! Everything the callbacks need lives behind `Context::user`, including the page
//! tables, so the generated code never sees a Rust type.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use recomp_abi::{Context, Host, Library, EXIT_BUDGET, EXIT_NONE, EXIT_UNWIND};
use zakuro_cpu::Exit;

use crate::interp::{self, Bridge, End};
use crate::kernel::Kernel;
use crate::layout::Image;
use crate::mem::Memory;

fn open_photo_album(root: &std::path::Path) -> std::io::Result<()> {
    let path = std::path::absolute(Kernel::export_photos(root)?)?;
    #[cfg(windows)]
    let browser = "explorer.exe";
    #[cfg(target_os = "macos")]
    let browser = "open";
    #[cfg(not(any(windows, target_os = "macos")))]
    let browser = "xdg-open";
    let mut child = std::process::Command::new(browser).arg(path).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// How much of the run a report keeps for the first offender lists.
const KEEP: usize = 8;

/// `std::env::var_os` on Windows is a call into the process environment, not a table read.
/// The trace gates below sit in the per-slice path — the loop runs about two thousand slices
/// per frame — so reading them there costs more than the diagnostic they guard. Each is read
/// once; a run that wants to change one mid-flight can restart.
macro_rules! env_flag {
    ($name:literal) => {{
        static CACHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *CACHED.get_or_init(|| std::env::var_os($name).is_some())
    }};
}

macro_rules! env_text {
    ($name:literal) => {{
        static CACHED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        CACHED
            .get_or_init(|| {
                std::env::var_os($name).map(|value| value.to_string_lossy().into_owned())
            })
            .as_deref()
    }};
}

mod camera;
mod frame_rate;

/// Zero-cost calls in a row before the loop calls it a spin (one call per slice).
const IDLE_CALLS: u64 = 1 << 20;

/// How many deadlines one clock advance may step over before giving up. A jump that lands
/// on a frame boundary wakes the GPU rather than a waiter, so a single jump is not always
/// enough to make the machine run again.
const FRAME_STEPS: usize = 8;

#[derive(Default)]
pub struct Stats {
    /// guest instructions the budget paid for (recomp.h charges each block's count)
    pub instructions: u64,
    pub svcs: u64,
    pub svc_numbers: BTreeMap<u32, u64>,
    pub first_svcs: Vec<(u32, u32)>,
    /// addresses generated code asked the host for that the entry table does not know
    pub lookup_misses: u64,
    pub first_lookup_misses: Vec<u32>,
    pub interprets: u64,
    /// instructions the host ran itself because the library had no code there
    pub bridged: u64,
    pub bridges: u64,
    pub first_bridges: Vec<u32>,
    pub first_interprets: Vec<(u32, u32)>,
    pub budget_exits: u64,
    /// calls that came straight back without spending an instruction
    pub stalls: u64,
}

/// Where the run was the last time it came up for air. A watchdog thread reads this, so a
/// guest that never hands control back can still be named: the pc it stopped at is the only
/// thing a stuck run has to say, and waiting for the run to end to hear it is too late.
pub struct Progress {
    pub ticks: AtomicU64,
    pub frames: AtomicU64,
    pub pc: AtomicU32,
    pub thread: AtomicU32,
}

impl Progress {
    const fn new() -> Progress {
        Progress {
            ticks: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            pc: AtomicU32::new(0),
            thread: AtomicU32::new(0),
        }
    }

    pub fn note(&self, ticks: u64, frames: u64, pc: u32, thread: u32) {
        self.ticks.store(ticks, Ordering::Relaxed);
        self.frames.store(frames, Ordering::Relaxed);
        self.pc.store(pc, Ordering::Relaxed);
        self.thread.store(thread, Ordering::Relaxed);
    }

    pub fn read(&self) -> (u64, u64, u32, u32) {
        (
            self.ticks.load(Ordering::Relaxed),
            self.frames.load(Ordering::Relaxed),
            self.pc.load(Ordering::Relaxed),
            self.thread.load(Ordering::Relaxed),
        )
    }
}

/// What the run was doing when it last came up for air
pub static PROGRESS: Progress = Progress::new();

/// Why the loop stopped.
#[derive(Debug)]
pub enum Stop {
    /// the run used up the budget the caller gave it
    Budget,
    WindowClosed,
    /// generated code ran into an instruction the frontend did not translate
    Interpret(u32, u32),
    /// generated code set EXIT_UNWIND: it could not go on (stale code, stack, or a
    /// hook that refused to run)
    Unwind,
    /// the guest returned out of the top frame
    Returned,
    /// something kept handing control back without moving
    Stalled,
    /// an exit code this host does not know
    Unexpected(u32),
}

impl Stop {
    pub fn describe(&self) -> String {
        match self {
            Stop::Budget => "budget".to_owned(),
            Stop::WindowClosed => "window_closed".to_owned(),
            Stop::Interpret(address, opcode) => {
                format!("interpret at {address:#010X} ({opcode:#010X})")
            }
            Stop::Returned => "returned".to_owned(),
            Stop::Unwind => "unwind".to_owned(),
            Stop::Stalled => "stalled".to_owned(),
            Stop::Unexpected(exit) => format!("unexpected exit {exit}"),
        }
    }
}

/// Where a thread that gave way left off: the guest's own registers.
#[derive(Clone, Copy)]
struct Saved {
    regs: [u32; 16],
    thumb: bool,
    tls: u32,
    /// s0..s31 as they stood when this thread gave way. The console's kernel saves and
    /// restores the FPU with the rest of a thread's context (Azahar does the same in
    /// `ARM_Dynarmic::SaveContext`, arm_dynarmic.cpp:294, which stores `fpu_registers` and
    /// `fpscr` per thread), so a thread must never see another's VFP file.
    vfp: [u32; 32],
    fpscr: u32,
    /// n, z, c, v, q and ge as they stood when this thread gave way. The generated code
    /// keeps the condition flags in the Context between blocks (SYNC_IN/SYNC_OUT) and a
    /// conditional branch in a later block reads them, so they are thread state: a switch
    /// that carried the previous thread's flags into the next one would send a compare's
    /// follow-up down the wrong side.
    flags: [u8; 6],
    /// the handle the guest knows this thread by
    handle: u32,
    saved_frame: u64,
}

/// the lr a started thread returns to: no code lives here, so the run loop
/// reads it as "this thread ran off its end" and retires it
const THREAD_RETURN: u32 = 0xFFFF_FFF0;

/// `MIRAI_ROTATE_ALL=1`: let the millisecond timer hand the machine to a *lower* priority
/// thread too. Off by default: the console only round-robins threads that share a priority,
/// and rotating across priorities splits a frame between two threads with a clear in between.
static ROTATE_ALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `MIRAI_EVENT_IMMEDIATE=1`: clear a woken thread's events as soon as they are taken, the
/// behaviour this host had before the deferred clear. Kept for A/B only.
static IMMEDIATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The part of the audio settings that decides which stream is opened: the named device
/// (`None` and a blank name both mean the system default) and the queue target in video
/// frames. Volume and mute are read every frame through `audio_gain` and never reopen the
/// device, so they stay out of this key.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AudioKey {
    device: Option<String>,
    buffer_frames: u32,
}

impl AudioKey {
    fn of(settings: &crate::config::AudioConfig) -> AudioKey {
        let device = settings
            .device
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        AudioKey {
            device,
            buffer_frames: settings.buffer_frames,
        }
    }
}

pub struct Engine {
    pub memory: Memory,
    pub library: Library,
    pub kernel: Kernel,
    pub ctx: Context,
    pub stats: Stats,
    /// Where the guest is, after `start`.
    pub entry: u32,
    pub recent: std::collections::VecDeque<(u32, u32, u32)>,
    /// last value of every address in `MIRAI_WATCH`, which takes a comma list
    watch_last: Vec<u32>,
    poked: bool,
    /// `MIRAI_SIGNAL_AT` fired once, so the one signal it asks for stays a single event
    signal_probed: bool,
    /// Set by the `interpret` callback for the current call, so the loop can say which
    /// instruction the frontend left out instead of a bare "unwind".
    last_interpret: Option<(u32, u32)>,
    /// the interpreter the run bridges holes with
    bridge: Bridge,
    /// set when a lookup miss was bridged and the run can go on at the pc it stopped at
    bridge_here: bool,
    /// why a bridge stopped for good, when it did not reach code
    bridge_failed: Option<End>,
    /// instructions a bridge paid that the run has not charged yet
    bridge_paid: u64,
    /// the context to load at the next chance to switch to another thread
    pending: Option<Saved>,
    /// set when the running thread parked or exited, so the next unwind is a real chance
    /// to switch. A lookup miss the bridge fills unwinds too, and that thread is still
    /// running: it must keep the machine.
    gave_way: bool,
    /// threads that are asleep, by handle, with the context they gave way at
    parked: std::collections::BTreeMap<u32, Saved>,
    /// threads that can run: created but never given the machine, or woken since
    ready: std::collections::VecDeque<Saved>,
    /// blocks a thread may keep the machine before the next thread in `ready` gets it.
    /// The 3DS kernel schedules on a timer, so a thread that spins without an svc still
    /// yields; running cooperatively here starves whoever would break the spin. Zero
    /// switches only when the running thread parks or exits.
    preempt: u32,
    preempt_from_frame: Option<u64>,
    /// blocks left in the running thread's slice
    preempt_left: u32,
    /// when the guest kernel's scheduler timer next fires, in instructions. The console's
    /// kernel runs it every millisecond whether or not any thread asks for anything: it
    /// hands out the wakes that are already due and re-schedules, which is the only way a
    /// thread spinning at full speed ever loses the machine. Zero turns it off.
    next_sched: u64,
    /// `MIRAI_TRACE_SPAN=<start>:<end>`: the registers of every instruction the
    /// interpreter runs in that range, for code the library has no block for
    trace_span: Option<(u32, u32)>,
    /// how many of those instructions are still worth reporting
    trace_left: u32,
    /// virtual clock jumps, for the report
    pub clock_jumps: u64,
    /// `MIRAI_TRACE_AT`: every time the run reached one address, with what it held
    pub at_log: Vec<(u32, u32, u32, u32, u32)>,
    pub calltap: Option<(u32, u32)>,
    /// MIRAI_TRACE_REGS: block entries whose registers get printed.
    pub trace_regs: Vec<u32>,
    pub trace_regs_log: usize,
    pub sound_obj_log: usize,
    /// `MIRAI_HOT`: dispatch counts per (thread, at), so a long run can say where the
    /// time went instead of only where it stopped
    pub hot: std::collections::HashMap<(u32, u32), u64>,
    hot_on: bool,
    /// `MIRAI_HOT_AT_FRAME=<frames>`: drop the dispatch table once the run has drawn that
    /// many frames, so the profile describes the phase under test instead of the whole boot
    hot_from_frame: Option<u64>,
    hot_from_done: bool,
    /// `MIRAI_PC_HIST=<thread hex>`: sample that thread's pc at every budget slice end, so a
    /// thread that spins without parking can be named instead of guessed at
    pc_hist: Option<u32>,
    /// `MIRAI_PC_HIST=*`: sample every thread, not just the one named, so a phase whose work
    /// lives on worker threads (video decode) is profiled where it actually runs
    pc_hist_every_thread: bool,
    /// `MIRAI_PC_HIST_AT_FRAME=<frames>`: only sample once the run has drawn that many
    /// frames, so a profile describes the phase under test instead of the boot
    pc_hist_from_frame: u64,
    pc_counts: std::collections::HashMap<(u32, u32), u32>,
    /// the instruction count the pc sampler next fires at, so it samples every 4096
    /// instructions instead of once per slice
    next_pc_sample: u64,
    /// `MIRAI_INTERP_ALL`: no generated code at all, the title's own instructions go through
    /// the interpreter, so a difference against the recompiled run is the recompiler's
    interp_all: bool,
    /// `MIRAI_INTERP_FRAME=<frames>`: turn `interp_all` on once the run has drawn that many
    /// frames, so boot stays in generated code and only the frame under test is interpreted
    interp_from_frame: Option<u64>,
    /// `MIRAI_BEAT=<instructions>`: a progress line every that many instructions, for a run
    /// that looks stuck from outside
    beat: Option<u64>,
    next_beat: u64,
    /// `MIRAI_PROFILE=1`: split the run's wall time between the host's own work and the
    /// recompiled code, so a slow run says which side to look at instead of leaving it to
    /// guesswork. Two clock reads per slice cost more than the measurement is worth unless
    /// it was asked for.
    pub profile: bool,
    pub profile_host: std::time::Duration,
    pub profile_code: std::time::Duration,
    pub profile_slices: u64,
    /// `MIRAI_PROFILE`: the svc handler runs inside the code call, so the guest's own time
    /// bucket would hide the services (a GPU command list, a savedata read) behind the
    /// recompiled instructions. Timed separately to tell one from the other.
    pub profile_svc: std::time::Duration,
    pub profile_svcs: u64,
    /// wall time per svc number, so the one service that eats the frame is named
    pub profile_svc_time: std::collections::BTreeMap<u32, std::time::Duration>,
    profile_last_code_end: Option<std::time::Instant>,
    /// `MIRAI_SNAPSHOT=<dir>`: a PNG per screen every `MIRAI_SNAPSHOT_EVERY` frames, so a
    /// long run shows what the title drew instead of only where it stopped
    snapshot: Option<std::path::PathBuf>,
    snapshot_every: u64,
    snapshot_from: u64,
    last_snapshot: u64,
    /// `MIRAI_THREADS_AT=<frame[,frame...]>`: every thread's state at those frames, so a
    /// machine that stops drawing an hour before the run ends is caught when it stops
    /// instead of when the budget runs out
    threads_at: Vec<u64>,
    threads_done: usize,
    /// `MIRAI_POKE_FRAME`: (frame, address, value, bytes) writes from outside the guest, for
    /// asking a stalled thread's word whether it is the one it is waiting on
    pokes: Vec<(u64, u32, u32, usize)>,
    poke_done: usize,
    /// MIRAI_DUMP_AT=<0xADDR>:<0xLEN>: the same region's raw bytes beside every snapshot, so a
    /// framebuffer can be taken apart offline
    dump: Option<(u32, u32)>,
    last_lcd: String,
    /// when a window is open: where the guest thread hands each presented frame, and the
    /// last frame it handed over, so a still screen costs no copy
    panels: Option<crate::window::Screens>,
    frame_rate: frame_rate::FrameRate,
    /// the sound output, opened from the page's audio settings on the first run unless
    /// MIRAI_NO_AUDIO asked not to, and reopened when the device or queue target changes
    audio_output: Option<crate::audio::Output>,
    /// the device/queue key the output (or the last failed start) was built from, so the
    /// same settings seen again do not reopen the device; `None` until the first sync
    audio_applied: Option<AudioKey>,
    click_last: [i16; 2],
    /// `MIRAI_NO_AUDIO`: never open the output, so the run stays silent
    audio_output_off: bool,
    /// the last frame the window's events were polled; many slices share one frame
    last_input_frame: u64,
    /// `MIRAI_INPUT=<path>`: a file of commands read a line at a time, so input does not need
    /// the desktop, and the byte the last command ended at, so each line runs once
    input_path: Option<std::path::PathBuf>,
    input_offset: u64,
    /// the touch the commands asked for, which outranks the window's mouse while it is set
    input_touch: Option<Option<(u16, u16)>>,
    /// `at <frame> <command>` lines, run when the guest reaches that frame, so a run is
    /// scripted in the guest's own time instead of the caller's
    input_at: Vec<(u64, String)>,
    /// when the next presented frame is due; re-based on every frame so no debt accrues
    pace_next: Option<std::time::Instant>,
    /// whether an expired sleep wakes its thread even when the running thread never parks:
    /// `MIRAI_NO_TIMER=1` turns it off, to compare a run against the old hung-clock behaviour
    reap_timers: bool,
    // Boxed so the pointers in Context stay valid: the Context lives inside this engine,
    // and the engine is always behind a Box (see `new`).
    #[allow(dead_code)] // owned only so `Context::vfp`/`fpscr` have somewhere to point
    vfp: Box<[u32; 32]>,
    #[allow(dead_code)] // same: the guest writes FPSCR through the Context pointer
    fpscr: Box<u32>,
}

impl Engine {
    /// Builds an engine around a loaded library. The returned `Box` must be the only
    /// owner: `Context::user` points back at it.
    pub fn new(memory: Memory, library: Library) -> Box<Engine> {
        let vfp = Box::new([0u32; 32]);
        let fpscr = Box::new(0u32);
        let (read_pages, write_pages) = memory.tables();
        // safe: an all-zero Context is a valid starting point; every field that must not
        // be zero is assigned right below
        let mut ctx: Context = unsafe { std::mem::zeroed() };
        ctx.read_pages = read_pages;
        ctx.write_pages = write_pages;
        ctx.vfp = vfp.as_ptr() as *mut u32;
        ctx.fpscr = &*fpscr as *const u32 as *mut u32;
        ctx.host = &HOST;
        // svcs are not self-answered: the clock and the lent mutex go through the host
        ctx.tick_at = recomp_abi::NO_TICKS;
        ctx.held_floor = recomp_abi::NOTHING_HELD;
        // `MIRAI_PREEMPT` turns the timer on: N blocks per thread before the next ready
        // thread gets the machine. Unset keeps the cooperative model this host had.
        let preempt = std::env::var_os("MIRAI_PREEMPT")
            .and_then(|text| text.to_string_lossy().parse::<u32>().ok())
            .unwrap_or(0);
        // `MIRAI_PREEMPT_FROM_FRAME`: leave the boot phase cooperative (its timing is
        // fragile) and only start the timer switch once the title is up, which is where a
        // thread that never parks can starve the frame loop.
        let preempt_from_frame = std::env::var_os("MIRAI_PREEMPT_FROM_FRAME")
            .and_then(|text| text.to_string_lossy().parse::<u64>().ok());
        ROTATE_ALL.store(
            std::env::var_os("MIRAI_ROTATE_ALL").is_some(),
            std::sync::atomic::Ordering::Relaxed,
        );
        IMMEDIATE.store(
            std::env::var_os("MIRAI_EVENT_IMMEDIATE").is_some(),
            std::sync::atomic::Ordering::Relaxed,
        );
        let mut engine = Box::new(Engine {
            memory,
            library,
            kernel: Kernel::default(),
            ctx,
            stats: Stats::default(),
            entry: 0,
            recent: std::collections::VecDeque::new(),
            watch_last: Vec::new(),
            poked: false,
            signal_probed: false,
            last_interpret: None,
            bridge: Bridge::default(),
            interp_all: std::env::var_os("MIRAI_INTERP_ALL").is_some(),
            interp_from_frame: std::env::var_os("MIRAI_INTERP_FRAME")
                .and_then(|text| text.to_string_lossy().parse::<u64>().ok()),
            bridge_here: false,
            bridge_failed: None,
            bridge_paid: 0,
            pending: None,
            gave_way: false,
            parked: std::collections::BTreeMap::new(),
            ready: std::collections::VecDeque::new(),
            preempt,
            preempt_from_frame,
            preempt_left: preempt,
            // Off unless asked for: with it on the boot stops at f896 and the run reaches a
            // quarter of the command lists, because a wake delivered here takes the event's
            // flag away from the thread that would have run a moment later. The gate above is
            // what makes it usable past the boot; the underlying starvation is still unsolved.
            // On from the first instruction, the way the console's scheduler timer runs. It
            // used to be off by default because the boot died at f896 with it: the condition
            // flags were shared by every thread's context, so a switch handed the next thread
            // the previous one's flags and a compare's branch went the wrong way. With the
            // flags carried per thread (`Saved::flags`) the boot runs to the title with the
            // timer on, so there is no reason to start cooperative. `MIRAI_NO_TIMER=1` turns
            // the reap off for an A/B against the old behaviour.
            next_sched: if std::env::var_os("MIRAI_NO_TIMER").is_some() {
                0
            } else {
                crate::kernel::SCHED_TICKS
            },
            clock_jumps: 0,
            trace_span: std::env::var_os("MIRAI_TRACE_SPAN").and_then(|text| {
                let text = text.to_string_lossy();
                let (start, end) = text.split_once(':')?;
                let parse = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok();
                Some((parse(start)?, parse(end)?))
            }),
            trace_left: 400,
            at_log: Vec::new(),
            calltap: std::env::var("MIRAI_CALLTAP").ok().and_then(|text| {
                let (a, b) = text.split_once(':')?;
                Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
            }),
            trace_regs: std::env::var_os("MIRAI_TRACE_REGS")
                .map(|text| {
                    text.to_string_lossy()
                        .split(',')
                        .filter_map(|one| {
                            u32::from_str_radix(one.trim().trim_start_matches("0x"), 16).ok()
                        })
                        .collect()
                })
                .unwrap_or_default(),
            trace_regs_log: 0,
            sound_obj_log: 0,
            hot: std::collections::HashMap::new(),
            hot_on: std::env::var_os("MIRAI_HOT").is_some(),
            hot_from_frame: std::env::var_os("MIRAI_HOT_AT_FRAME")
                .and_then(|text| text.to_string_lossy().trim().parse().ok()),
            hot_from_done: false,
            pc_hist: std::env::var_os("MIRAI_PC_HIST").and_then(|text| {
                let text = text.to_string_lossy();
                if text.trim() == "*" {
                    Some(0)
                } else {
                    u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
                }
            }),
            pc_hist_every_thread: std::env::var_os("MIRAI_PC_HIST")
                .is_some_and(|text| text.to_string_lossy().trim() == "*"),
            pc_hist_from_frame: std::env::var_os("MIRAI_PC_HIST_AT_FRAME")
                .and_then(|text| text.to_string_lossy().trim().parse().ok())
                .unwrap_or(0),
            pc_counts: std::collections::HashMap::new(),
            next_pc_sample: 0,
            beat: std::env::var_os("MIRAI_BEAT")
                .and_then(|text| text.to_string_lossy().parse::<u64>().ok())
                .filter(|beat| *beat > 0),
            next_beat: 0,
            profile: std::env::var_os("MIRAI_PROFILE").is_some(),
            profile_host: std::time::Duration::ZERO,
            profile_code: std::time::Duration::ZERO,
            profile_slices: 0,
            profile_last_code_end: None,
            profile_svc: std::time::Duration::ZERO,
            profile_svcs: 0,
            profile_svc_time: std::collections::BTreeMap::new(),
            snapshot: std::env::var_os("MIRAI_SNAPSHOT").map(std::path::PathBuf::from),
            last_lcd: String::new(),
            threads_at: {
                let mut frames: Vec<u64> = std::env::var_os("MIRAI_THREADS_AT")
                    .map(|text| {
                        text.to_string_lossy()
                            .split(',')
                            .filter_map(|part| part.trim().parse::<u64>().ok())
                            .collect()
                    })
                    .unwrap_or_default();
                frames.sort_unstable();
                frames
            },
            threads_done: 0,
            pokes: std::env::var_os("MIRAI_POKE_FRAME")
                .map(|text| {
                    let mut pokes: Vec<(u64, u32, u32, usize)> = text
                        .to_string_lossy()
                        .split(';')
                        .filter_map(|part| {
                            let (when, write) = part.trim().split_once(':')?;
                            let (address, value) = write.split_once('=')?;
                            let (value, size) = match value.split_once(':') {
                                Some((value, size)) => (value, size),
                                None => (value, "4"),
                            };
                            let number = |text: &str| {
                                let text = text.trim();
                                match text.strip_prefix("0x") {
                                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                                    None => text.parse().ok(),
                                }
                            };
                            Some((
                                when.trim().parse().ok()?,
                                number(address)?,
                                number(value)?,
                                size.trim().parse().ok()?,
                            ))
                        })
                        .collect();
                    pokes.sort_unstable_by_key(|poke| poke.0);
                    pokes
                })
                .unwrap_or_default(),
            poke_done: 0,
            dump: std::env::var_os("MIRAI_DUMP_AT").and_then(|text| {
                let text = text.to_string_lossy().into_owned();
                let (address, len) = text.split_once(':')?;
                Some((
                    u32::from_str_radix(address.trim_start_matches("0x"), 16).ok()?,
                    u32::from_str_radix(len.trim_start_matches("0x"), 16).ok()?,
                ))
            }),
            snapshot_every: std::env::var_os("MIRAI_SNAPSHOT_EVERY")
                .and_then(|text| text.to_string_lossy().parse::<u64>().ok())
                .filter(|every| *every > 0)
                .unwrap_or(60),
            snapshot_from: env_text!("MIRAI_SNAPSHOT_FROM")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            last_snapshot: 0,
            panels: None,
            frame_rate: frame_rate::FrameRate::default(),
            audio_output: None,
            audio_applied: None,
            click_last: [0; 2],
            audio_output_off: std::env::var_os("MIRAI_NO_AUDIO").is_some()
                || std::env::var_os("MIRAI_INPUT").is_some(),
            last_input_frame: u64::MAX,
            input_path: std::env::var_os("MIRAI_INPUT").map(std::path::PathBuf::from),
            input_offset: 0,
            input_touch: None,
            input_at: Vec::new(),
            pace_next: None,
            reap_timers: std::env::var_os("MIRAI_NO_TIMER").is_none(),
            vfp,
            fpscr,
        });
        let back = &mut *engine as *mut Engine;
        engine.ctx.user = back as *mut c_void;
        if let Some(text) = env_text!("MIRAI_POKE") {
            if let Some((address, value)) = text.split_once(':') {
                let parse =
                    |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0);
                let (address, value) = (parse(address), parse(value));
                engine.memory.write_u32(0, address, value);
                eprintln!("poke: [{address:#010X}] = {value:#010X}");
            }
        }
        if let Some(text) = env_text!("MIRAI_NEAR") {
            let wanted = u32::from_str_radix(text.trim_start_matches("0x"), 16).unwrap_or(0);
            let entries = engine.library.entries();
            let index = entries.partition_point(|entry| entry.address <= wanted);
            if index > 0 {
                eprintln!(
                    "near: entry {:#010X} <= {:#010X}",
                    entries[index - 1].address,
                    wanted
                );
            }
            for entry in &entries[index.saturating_sub(2)..(index + 2).min(entries.len())] {
                eprintln!("near: entry {:#010X}", entry.address);
            }
        }
        engine
    }

    /// Hands the frames this run produces to a window: the window lives on the guest's thread,
    /// because it shows the images the GPU keeps and only that thread drives the GPU.
    pub fn watch_window(&mut self, screens: crate::window::Screens) {
        self.panels = Some(screens);
    }

    pub fn return_to_launcher(&self) -> bool {
        self.panels
            .as_ref()
            .is_some_and(|screens| screens.return_to_launcher())
    }

    /// Opens, reopens or keeps the sound output for `settings`. The device/queue key is
    /// remembered even when the start fails, so a device that will not open is retried only
    /// when the page changes the device or queue target, not every frame. A restart drops
    /// the old stream first and leaves the run silent when the new one fails.
    /// `MIRAI_NO_AUDIO` wins and keeps the run silent.
    fn sync_audio(&mut self, settings: &crate::config::AudioConfig) {
        if self.audio_output_off {
            return;
        }
        let key = AudioKey::of(settings);
        let fallback = self.audio_applied.as_ref() == Some(&key);
        if fallback
            && !self
                .audio_output
                .as_ref()
                .is_some_and(|o| o.needs_fallback())
        {
            return;
        }
        self.audio_output = None;
        match crate::audio::Output::start(settings, fallback) {
            Ok(output) => self.audio_output = Some(output),
            Err(error) => eprintln!("audio: no output ({error}); running silent"),
        }
        self.audio_applied = Some(key);
    }

    /// `MIRAI_NO_PACE=1`: let a watched run go as fast as the host can. Read once, because the
    /// frame path asks for it.
    fn no_pace() -> bool {
        static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *OFF.get_or_init(|| std::env::var_os("MIRAI_NO_PACE").is_some())
    }

    /// Hands one key to the kernel, the same way the window's own keys go, so a script and a
    /// person are the same input.
    fn typed(&mut self, key: crate::window::Typed) {
        use crate::window::Typed;
        match key {
            Typed::Char(character) => self.kernel.keyboard_typed(character),
            Typed::Backspace => self.kernel.keyboard_backspace(),
            Typed::Set(text) => self.kernel.keyboard_set_text(text),
            Typed::Enter => {
                self.kernel.keyboard_finish(&mut self.memory);
            }
            Typed::Escape => {
                if self.kernel.keyboard_text().is_some() {
                    self.kernel.keyboard_cancel(&mut self.memory);
                }
            }
        }
    }

    /// The UI needs events before drawing; normal play samples as late as possible, so input
    /// arriving even at presentation still catches this frame. Both paths pump events only once.
    fn poll_input(&mut self, pumped: bool) {
        let Some(panels) = self.panels.as_mut() else {
            return;
        };
        if !pumped {
            panels.pump_events();
        }
        let input = panels.take_input(pumped);
        let now = std::time::Instant::now();
        let batch = self.kernel.hid_batch();
        if input.pad_events.is_empty() {
            self.kernel.set_pad(input.pad);
        } else {
            let edges = edge_ticks(batch, now, &input.pad_events, |a, b| a != b);
            self.kernel.set_pad_events(&edges);
        }
        if self.input_touch.is_none() && !input.touch_events.is_empty() {
            let edges = edge_ticks(batch, now, &input.touch_events, |a, b| {
                a.is_some() != b.is_some()
            });
            self.kernel.set_touch_events(&edges);
        }
        self.kernel.set_circle_pad(input.circle.0, input.circle.1);
        if let Some((acceleration, rate)) = input.motion {
            self.kernel.set_motion(acceleration, rate);
        } else {
            self.kernel.clear_motion();
        }
        let keys = panels.typed();
        if !keys.is_empty() && env_flag!("MIRAI_APT_TRACE") {
            eprintln!("engine: keys {keys:?}");
        }
        for key in keys {
            self.typed(key);
        }
    }

    /// Runs the whole lines `MIRAI_INPUT` has grown since the last frame: a line still being
    /// written waits for its newline, and a shorter file starts over so a caller can rewrite it.
    fn drain_input(&mut self) {
        self.run_due_commands();
        self.read_input_file();
        // The file may also have just had an already-due at command appended.
        self.run_due_commands();
    }

    fn run_due_commands(&mut self) {
        while self
            .input_at
            .first()
            .is_some_and(|entry| entry.0 <= self.kernel.frames)
        {
            let (_, line) = self.input_at.remove(0);
            self.command(&line);
        }
    }

    fn read_input_file(&mut self) {
        use std::io::{Read, Seek};

        let Some(path) = &self.input_path else {
            return;
        };
        // Only check when the input file is explicitly enabled; once per frame, not on every
        // slice.
        let len = std::fs::metadata(path).map(|data| data.len()).unwrap_or(0);
        if len < self.input_offset {
            // a shorter file was rewritten: start over, so a caller can replace the script
            self.input_offset = 0;
        }
        if len <= self.input_offset {
            return;
        }
        let Ok(mut file) = std::fs::File::open(path) else {
            return;
        };
        if file.metadata().map(|data| data.len()).unwrap_or(0) < self.input_offset {
            self.input_offset = 0;
        }
        if file
            .seek(std::io::SeekFrom::Start(self.input_offset))
            .is_err()
        {
            return;
        }
        let mut text = String::new();
        if file.read_to_string(&mut text).is_err() {
            return;
        }
        let Some(end) = text.rfind('\n') else {
            return;
        };
        let done = text[..=end].to_string();
        self.input_offset += done.len() as u64;
        for line in done.lines() {
            self.command(line.trim());
        }
    }

    /// One `MIRAI_INPUT` command: `text`, `enter`, `backspace`, `escape`, `touch X Y`, `untouch`.
    fn command(&mut self, line: &str) {
        if line.is_empty() || line.starts_with('#') {
            return;
        }
        let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
        match name {
            "text" => {
                for character in rest.trim().chars() {
                    self.typed(crate::window::Typed::Char(character));
                }
            }
            "enter" => self.typed(crate::window::Typed::Enter),
            "backspace" => self.typed(crate::window::Typed::Backspace),
            // `poke <address> <value>`: write a word into the guest and let go of anyone
            // waiting on that address, so a stall can be tested while it is happening
            "search" => {
                let mut parts = rest.split_whitespace();
                let (Some(value), Some(start), Some(end)) =
                    (parts.next(), parts.next(), parts.next())
                else {
                    eprintln!("search: needs a value and an address range");
                    return;
                };
                let parse = |text: &str| u32::from_str_radix(text.trim_start_matches("0x"), 16);
                let (Ok(value), Ok(start), Ok(end)) = (parse(value), parse(start), parse(end))
                else {
                    eprintln!("search: value and range are hex numbers");
                    return;
                };
                let mut found = 0usize;
                let mut at = start & !3;
                const CHUNK: u32 = 0x10000;
                while at < end && found < 40 {
                    let take = CHUNK.min(end - at) as usize;
                    let bytes = self.memory.peek(at, take);
                    for offset in (0..take & !3).step_by(4) {
                        let word = u32::from_le_bytes([
                            bytes[offset],
                            bytes[offset + 1],
                            bytes[offset + 2],
                            bytes[offset + 3],
                        ]);
                        if word == value {
                            println!("search: {:#010X} holds {:#010X}", at + offset as u32, value);
                            found += 1;
                            if found >= 40 {
                                break;
                            }
                        }
                    }
                    at += CHUNK;
                }
                println!("search: {found} hit(s) for {value:#010X} in {start:#010X}..{end:#010X}");
            }
            "poke" => {
                let mut parts = rest.split_whitespace();
                let (Some(address), Some(value)) = (parts.next(), parts.next()) else {
                    eprintln!("poke: needs an address and a value");
                    return;
                };
                let parse = |text: &str| u32::from_str_radix(text.trim_start_matches("0x"), 16);
                let (Ok(address), Ok(value)) = (parse(address), parse(value)) else {
                    eprintln!("poke: address and value are hex numbers");
                    return;
                };
                self.memory.write(0, address, &value.to_le_bytes());
                self.kernel.release_address(address);
                eprintln!("poke: {value:#010X} at {address:#010X}");
            }
            // `dump`: every thread's state right now, so a run that stalls while the caller is
            // watching can be asked what it waits on without restarting it at a known frame
            // `hot`: forget the dispatch counts so far, so the dump that follows describes one
            // screen instead of the whole run
            "hot" => {
                self.hot.clear();
                eprintln!("hot: table cleared at frame {}", self.kernel.frames);
            }
            "dump" => {
                let frames = self.kernel.frames;
                eprintln!(
                    "threads: asked at frame {frames} instructions={} threads={} parked={} ready={}",
                    self.stats.instructions,
                    self.thread_count(),
                    self.parked_count(),
                    self.ready_count()
                );
                // whether the title is still polling its input block, and when it last did
                crate::mem::hid_report();
                // an event promised to a thread that never resumed is invisible in any
                // thread's own wait: it shows signaled, yet no waiter may take it
                if !self.kernel.claimed_events.is_empty() {
                    eprintln!(
                        "claimed: {:?}",
                        self.kernel
                            .claimed_events
                            .iter()
                            .map(|h| format!("{h:#06X}"))
                            .collect::<Vec<_>>()
                    );
                }
                self.dump_thread_stacks();
                // the sampled pc histogram, so a run that is killed from outside still
                // reports what it sampled
                self.dump_pc_hist();
            }
            "escape" => self.typed(crate::window::Typed::Escape),
            "touch" => {
                let mut numbers = rest
                    .split_whitespace()
                    .filter_map(|number| number.parse::<u16>().ok());
                if let (Some(x), Some(y)) = (numbers.next(), numbers.next()) {
                    self.input_touch = Some(Some((x, y)));
                    eprintln!("input: touch {x},{y}");
                }
            }
            "untouch" => {
                self.input_touch = Some(None);
                eprintln!("input: touch released");
            }
            // Like press, this overrides only the current poll. Continuous stick input must
            // refresh the setting each time.
            "circle" => {
                let mut axes = rest.split_whitespace().map(str::parse::<i16>);
                if let (Some(Ok(x)), Some(Ok(y))) = (axes.next(), axes.next()) {
                    self.kernel.set_circle_pad(x, y);
                } else {
                    eprintln!("input: circle needs two signed coordinates");
                }
            }
            // `press A`, `press Down,A`: hold those buttons; `release` lets them all go
            "press" => {
                let mut pad = 0u32;
                for name in
                    rest.split(|character: char| character == ',' || character.is_whitespace())
                {
                    match button(name.trim()) {
                        Some(bit) => pad |= 1 << bit,
                        None => eprintln!("input: {name:?} is not a button"),
                    }
                }
                self.kernel.set_pad(pad);
                eprintln!("input: buttons {pad:#05X}");
            }
            "release" => {
                self.kernel.set_pad(0);
                eprintln!("input: buttons released");
            }
            // `signal <handle>`: set an event from outside the guest, so a thread parked on a
            // signal that only a service would send can be handed one while it is happening
            "signal" => match u32::from_str_radix(rest.trim().trim_start_matches("0x"), 16) {
                Ok(handle) => {
                    let done = self.kernel.force_event(handle, true);
                    eprintln!("input: signal {handle:#06X} signalled={done}");
                }
                Err(_) => eprintln!("signal: needs a handle in hex"),
            },
            // `home`: queue the applet manager notification, the only thing that tells a
            // running title to wrap up and write its save
            "home" => {
                self.kernel.hold_notification(1);
                eprintln!("input: home button notification queued");
            }
            "close" => {
                self.kernel.hold_notification(11);
                eprintln!("input: order-to-close notification queued");
            } // `interp`: from here on run the title's own instructions through the interpreter
            // instead of the recompiled code, so a frame that behaves wrongly in generated
            // code can be asked again un-recompiled without paying for the whole boot
            "interp" => {
                self.interp_all = true;
                eprintln!("input: interpreting from frame {}", self.kernel.frames);
            }
            "at" => {
                let (frame, rest) = rest.trim().split_once(' ').unwrap_or((rest.trim(), ""));
                let frame = frame.parse::<u64>().ok();
                let rest = rest.trim();
                if let Some(frame) = frame.filter(|_| !rest.is_empty()) {
                    self.input_at.push((frame, rest.to_string()));
                    self.input_at.sort_by_key(|entry| entry.0);
                }
            }
            other => eprintln!("input: no command called {other}"),
        }
    }

    /// Places the guest at the image's entry point the way the kernel starts a process:
    /// PC at `.text`, SP at the top of the main thread's stack, TLS in its page.
    pub fn start(&mut self, image: &Image) {
        self.entry = image.entry;
        self.ctx.r = [0; 16];
        self.ctx.r[13] = image.stack_top;
        self.ctx.r[15] = image.entry;
        self.ctx.thumb = 0;
        self.ctx.tls = image.tls;
    }

    /// Runs until `total` instructions have been paid for, or the code hands back
    /// control for a reason of its own. `slice` is the budget per call into the code
    /// (a block never spans two calls).
    pub fn run(&mut self, total: i64, slice: i32) -> Stop {
        take_timer_resolution();
        // `MIRAI_STOP_AT=<frame>`: end the run once the guest has presented that many frames.
        // A scripted run is measured in frames, not instructions, so this is the one number a
        // caller can pick ahead of time and trust: the instruction count per frame is not
        // constant across the boot, the movie and the menus.
        let stop_frame: Option<u64> = std::env::var_os("MIRAI_STOP_AT")
            .and_then(|text| text.to_string_lossy().parse::<u64>().ok());
        // `MIRAI_DUMPS=<frame>:<address>:<length>[;…]`: write a range of guest memory at chosen
        // frames, so two dumps a frame apart can be compared and the word that changed when a
        // scene started is found without guessing where a scene keeps its state.
        let dumps: Vec<(u64, u32, u32)> = std::env::var_os("MIRAI_DUMPS")
            .map(|text| {
                text.to_string_lossy()
                    .split(';')
                    .filter_map(|part| {
                        let mut fields = part.split(':');
                        let frame = fields.next()?.trim().parse::<u64>().ok()?;
                        let hex = |text: &str| {
                            u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
                        };
                        Some((frame, hex(fields.next()?)?, hex(fields.next()?)?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let dump_dir = std::env::var_os("MIRAI_DUMP_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let mut dumps_done = 0usize;
        /// What the window is handed for a screen: the GPU's image when it has one, the picture
        /// read back out of memory otherwise.
        fn shown<'a>(
            on_the_gpu: Option<zakuro_gpu::backend::GpuScreen>,
            picture: Option<&'a crate::gpu::Picture>,
        ) -> crate::window::Shown<'a> {
            match (on_the_gpu, picture) {
                (Some(screen), _) => crate::window::Shown::OnTheGpu(screen),
                (None, Some(picture)) => crate::window::Shown::InMemory(&picture.rgba),
                (None, None) => crate::window::Shown::InMemory(&[]),
            }
        }
        // the window's GPU is where the screens have to stay for it to show them without a
        // copy, so the renderer draws on the device the window made
        #[cfg(feature = "vulkan")]
        {
            let device = self.panels.as_ref().and_then(|panels| panels.device());
            self.kernel.gpu.enable_host_gpu(device);
        }
        self.kernel.prepare_audio();
        let paced = self.panels.is_some() || forced_pace();
        let mut last_report = None;
        let mut audio_peak = 0u16;
        // The sound output starts from the current settings: the page's audio config when
        // there is a window, the default AudioConfig in a headless run. `sync_audio` also
        // records the key, so a device that fails here is not retried until the settings
        // change; `MIRAI_NO_AUDIO` keeps the run silent.
        let audio_settings = self
            .panels
            .as_ref()
            .map(|panels| panels.audio_config())
            .unwrap_or_default();
        self.sync_audio(&audio_settings);
        let mut phase_kernel_sum = std::time::Duration::ZERO;
        let mut phase_wall = std::time::Instant::now();
        let mut present_sum = std::time::Duration::ZERO;
        let mut present_count = 0u64;
        // `MIRAI_PHASE_LOG`: how much of a presented frame went into waiting for the frame
        // clock. A frame that costs 40 ms with 9 ms of guest work says the wait is the bug.
        let mut pace_wait_sum = std::time::Duration::ZERO;
        let mut pace_frames = 0u64;
        // `MIRAI_SPLIT_LOG`: split a presented frame's wall time into guest code, the
        // kernel's per-slice step, the present call, the pace sleep and the window event
        // poll, so the part that grew can be named instead of guessed at.
        let split_on = env_flag!("MIRAI_SPLIT_LOG");
        let mut split_last = std::time::Instant::now();
        let mut split_frames = self.kernel.frames;
        let mut split_kernel = std::time::Duration::ZERO;
        let mut split_code = std::time::Duration::ZERO;
        let mut split_present = std::time::Duration::ZERO;
        let mut split_sleep = std::time::Duration::ZERO;
        let mut split_poll = std::time::Duration::ZERO;
        let mut split_iters = 0u64;
        let mut phase_iters = 0u64;
        let mut spent = 0i64;
        // A call that charges nothing is legitimate once in a while (a trampoline that
        // only sets the PC), but a run made only of such calls is a spin: bound it, so a
        // bug here reports instead of burning a core forever.
        let mut idle = 0u64;
        let mut hits = 0u64;
        loop {
            if spent >= total {
                return Stop::Budget;
            }
            let profile_start = if self.profile {
                Some(std::time::Instant::now())
            } else {
                None
            };
            if let (Some(now), Some(last_end)) = (profile_start, self.profile_last_code_end) {
                // everything since the code handed back: the tail of the last slice and the
                // head of this one, which is the host's own work
                self.profile_host += now.duration_since(last_end);
            }
            // the ABI's budget word is an int32_t, so the per-call slice is capped there;
            // a run longer than that just takes more calls
            let slice = slice.min((total - spent).min(i32::MAX as i64) as i32);
            if stop_frame.is_some_and(|stop| self.kernel.frames >= stop) {
                eprintln!("stop: frame {} reached (MIRAI_STOP_AT)", self.kernel.frames);
                return Stop::Returned;
            }
            // The kernel's clock is the instruction count, so timeouts, sleeps and the frame
            // interrupt all land on the same deterministic tick for the same input.
            self.kernel.ticks = self.stats.instructions;
            let phase_kernel = std::time::Instant::now();
            self.kernel.frame(&mut self.memory);
            if split_on {
                split_iters += 1;
            }
            let kernel_elapsed = phase_kernel.elapsed();
            phase_kernel_sum += kernel_elapsed;
            if split_on {
                split_kernel += kernel_elapsed;
            }
            phase_iters += 1;
            if phase_iters.is_multiple_of(60) && env_flag!("MIRAI_PHASE_LOG") {
                eprintln!(
                    "phase: iters={} kernel_avg={:.2}ms wall_avg={:.2}ms",
                    phase_iters,
                    phase_kernel_sum.as_secs_f64() * 1000.0 / 60.0,
                    phase_wall.elapsed().as_secs_f64() * 1000.0 / 60.0
                );
                phase_kernel_sum = std::time::Duration::ZERO;
                phase_wall = std::time::Instant::now();
            }
            // what the LCDs scan out, printed when it changes: a title that swaps buffers every
            // frame and a title that never swaps look the same in a single snapshot
            if env_flag!("MIRAI_LCD") {
                let summary = self.kernel.gpu.lcd_summary();
                if summary != self.last_lcd {
                    eprintln!("lcd: frame {} {}", self.kernel.frames, summary);
                    self.last_lcd = summary;
                }
            }
            // a picture every so many frames, so a run that lasts minutes says what the
            // title actually drew instead of only where it stopped
            let frames = self.kernel.frames;
            if split_on && frames != split_frames {
                let total = split_last.elapsed();
                let count = (frames - split_frames).max(1) as f64;
                let measured = split_kernel + split_code + split_present + split_sleep + split_poll;
                let iters = split_iters;
                let other = total.saturating_sub(measured);
                eprintln!(
                    "split: f{} n={:.0} iters={:.0} total={:.1}ms kernel={:.1} code={:.1} present={:.1} sleep={:.1} poll={:.1} other={:.1}",
                    frames,
                    count,
                    iters as f64 / count,
                    total.as_secs_f64() * 1000.0 / count,
                    split_kernel.as_secs_f64() * 1000.0 / count,
                    split_code.as_secs_f64() * 1000.0 / count,
                    split_present.as_secs_f64() * 1000.0 / count,
                    split_sleep.as_secs_f64() * 1000.0 / count,
                    split_poll.as_secs_f64() * 1000.0 / count,
                    other.as_secs_f64() * 1000.0 / count,
                );
                split_last = std::time::Instant::now();
                split_frames = frames;
                split_kernel = std::time::Duration::ZERO;
                split_code = std::time::Duration::ZERO;
                split_present = std::time::Duration::ZERO;
                split_sleep = std::time::Duration::ZERO;
                split_poll = std::time::Duration::ZERO;
                split_iters = 0;
            }
            // `MIRAI_THREADS_AT`: the state of every thread at frames the caller names, so a
            // stall that happens early is seen with the threads it happened to
            while self.threads_done < self.threads_at.len()
                && frames >= self.threads_at[self.threads_done]
            {
                eprintln!(
                    "threads: at frame {frames} instructions={} threads={} parked={} ready={}",
                    self.stats.instructions,
                    self.thread_count(),
                    self.parked_count(),
                    self.ready_count()
                );
                self.dump_thread_stacks();
                self.threads_done += 1;
            }
            // `MIRAI_POKE_FRAME=<frame>:<address>=<value>[:<size>];…`: write a word into the
            // guest's memory from outside at a named frame. A stall on "this word is not what
            // the thread waits for" can be answered by setting the word and watching, which
            // is cheaper and more honest than guessing what would have set it
            while self.poke_done < self.pokes.len() && frames >= self.pokes[self.poke_done].0 {
                let (_, address, value, size) = self.pokes[self.poke_done];
                self.memory.write(0, address, &value.to_le_bytes()[..size]);
                // a thread waiting on the word only wakes on the signal, not on the store:
                // hand it the release an arbitrate SIGNAL would
                self.kernel.release_address(address);
                eprintln!(
                    "poke at: frame {frames}: {size} bytes of {value:#010X} at {address:#010X}"
                );
                self.poke_done += 1;
            }
            // `MIRAI_HOT_AT_FRAME`: from this frame on the profile describes one phase, not
            // the whole boot, which is what a stall after a particular frame needs
            if !self.hot_from_done && self.hot_from_frame.is_some_and(|from| frames >= from) {
                self.hot_from_done = true;
                self.hot.clear();
                eprintln!("hot: table dropped at frame {frames}");
            }
            if self.snapshot.is_some()
                && frames >= self.snapshot_from
                && frames != self.last_snapshot
                && frames.is_multiple_of(self.snapshot_every)
            {
                self.last_snapshot = frames;
                if let Some(dir) = self.snapshot.clone() {
                    if let Err(message) = std::fs::create_dir_all(&dir) {
                        eprintln!("snapshot: {}: {message}", dir.display());
                    }
                }
                if let Some((address, len)) = self.dump {
                    if let Some(dir) = self.snapshot.clone() {
                        let bytes = self.memory.peek(address, len as usize);
                        let path = dir.join(format!("frame-{frames:06}.raw"));
                        if let Err(error) = std::fs::write(&path, &bytes) {
                            eprintln!("snapshot: {}: {error}", path.display());
                        }
                    }
                }
                if let Some(dir) = self.snapshot.clone() {
                    for screen in 0..2 {
                        let Some(picture) = self.kernel.gpu.picture_anywhere(&self.memory, screen)
                        else {
                            continue;
                        };
                        let name = match screen {
                            0 => format!("frame-{frames:06}.png"),
                            _ => format!("frame-{frames:06}-bottom.png"),
                        };
                        if let Err(message) = picture.save(&dir.join(name)) {
                            eprintln!("snapshot: {message}");
                        }
                    }
                }
            }
            let new_frame = frames != self.last_input_frame;
            if new_frame && paced {
                // The page may have changed the output device or queue target in the last
                // refresh: reopen the output before this frame's audio is queued. Volume and
                // mute are read through `audio_gain` every frame and never reopen the device.
                let audio_settings = self
                    .panels
                    .as_ref()
                    .map(|panels| panels.audio_config())
                    .unwrap_or_default();
                self.sync_audio(&audio_settings);
            }
            let mut audio = self.kernel.take_audio();
            if env_flag!("MIRAI_CLICK_LOG") {
                let mut previous = self.click_last;
                for (index, frame) in audio.iter().enumerate() {
                    let jump = (frame[0] as i32 - previous[0] as i32)
                        .abs()
                        .max((frame[1] as i32 - previous[1] as i32).abs());
                    if jump > 12000 {
                        eprintln!(
                            "click: f{} at sample {} jump={jump} ({} -> {})",
                            self.kernel.frames, index, previous[0], frame[0]
                        );
                    }
                    previous = *frame;
                }
                self.click_last = previous;
            }
            // the host's own volume: every sample below is what the output plays, so the peak
            // log reports the scaled ones too. A gain of one leaves the frame alone.
            let gain = self
                .panels
                .as_ref()
                .map(|panels| panels.audio_gain())
                .unwrap_or(1.0);
            if gain != 1.0 {
                for frame in &mut audio {
                    for sample in frame {
                        *sample = (*sample as f32 * gain).clamp(-32768.0, 32767.0) as i16;
                    }
                }
            }
            if let Some(output) = self.audio_output.as_mut() {
                output.push(&audio);
            }
            if !audio.is_empty() && env_flag!("MIRAI_AUDIO_LOG") {
                for sample in audio.iter().flatten() {
                    audio_peak = audio_peak.max(sample.unsigned_abs());
                }
                if frames.is_multiple_of(120) && last_report != Some(frames) {
                    last_report = Some(frames);
                    let stats = self
                        .audio_output
                        .as_ref()
                        .map(|output| output.stats())
                        .unwrap_or_default();
                    eprintln!("audio: f{frames} peak {audio_peak}, {stats}");
                    audio_peak = 0;
                }
            }
            // Send the already-mixed samples first, then wait for the sound card. Sample input
            // after waiting so a key pressed just now does not wait out a display period; input
            // is still polled only once per frame, preserving event spacing.
            if paced && new_frame && frames != 0 && !Self::no_pace() {
                let period = std::time::Duration::from_secs_f64(
                    self.kernel.display_ticks as f64 / crate::kernel::CLOCK_HZ,
                );
                let now = std::time::Instant::now();
                if let Some(output) = &self.audio_output {
                    let wait = output.wait_time(self.kernel.audio_remainder_ms(), period);
                    if !wait.is_zero() {
                        std::thread::sleep(wait);
                    }
                    self.pace_next = None;
                } else {
                    if let Some(due) = self.pace_next {
                        if due > now {
                            std::thread::sleep(due - now);
                        }
                    }
                    self.pace_next = Some(std::time::Instant::now() + period);
                }
                let waited = now.elapsed();
                pace_wait_sum += waited;
                if split_on {
                    split_sleep += waited;
                }
            }
            let mut pumped = false;
            // The window: whoever is watching wants the screens as the title presents them,
            // which is once per presented frame, not once per PNG on a timer.
            if new_frame && frames != 0 && self.panels.is_some() {
                // Use the desktop's photo browser only for interactive sessions.
                if let Some(album) = self.kernel.take_photo_album() {
                    if let Err(err) = open_photo_album(&album) {
                        eprintln!("Cannot open photo album {}: {err}", album.display());
                    }
                }
                // the screens straight off the GPU when it still holds them, and a picture read
                // back out of memory only when it does not
                let top = self.kernel.gpu.screen_image(&self.memory, 0);
                let bottom = self.kernel.gpu.screen_image(&self.memory, 1);
                let top_picture = if top.is_none() {
                    self.kernel.gpu.picture_anywhere(&self.memory, 0)
                } else {
                    None
                };
                let bottom_picture = if bottom.is_none() {
                    self.kernel.gpu.picture_anywhere(&self.memory, 1)
                } else {
                    None
                };
                let (top_shown, bottom_shown) = (
                    shown(top, top_picture.as_ref()),
                    shown(bottom, bottom_picture.as_ref()),
                );
                if let Some(panels) = self.panels.as_mut() {
                    let caption = self.kernel.keyboard_text();
                    if panels.ui_active() || caption.is_some() {
                        let phase_poll = split_on.then(std::time::Instant::now);
                        panels.pump_events();
                        pumped = true;
                        if let Some(start) = phase_poll {
                            split_poll += start.elapsed();
                        }
                    }
                    let phase_present = std::time::Instant::now();
                    panels.present(top_shown, bottom_shown, caption);
                    if split_on {
                        split_present += phase_present.elapsed();
                    }
                    if env_flag!("MIRAI_PHASE_LOG") {
                        present_sum += phase_present.elapsed();
                        present_count += 1;
                        pace_frames += 1;
                        if present_count.is_multiple_of(60) {
                            eprintln!(
                                "present: avg={:.2}ms wait={:.2}ms f{}",
                                present_sum.as_secs_f64() * 1000.0 / 60.0,
                                pace_wait_sum.as_secs_f64() * 1000.0 / pace_frames as f64,
                                frames,
                            );
                            present_sum = std::time::Duration::ZERO;
                            pace_wait_sum = std::time::Duration::ZERO;
                            pace_frames = 0;
                        }
                    }
                }
            }
            if new_frame {
                self.last_input_frame = frames;
                let phase_poll = split_on.then(std::time::Instant::now);
                self.poll_input(pumped);
                if self.panels.as_ref().is_some_and(|panels| !panels.is_open()) {
                    return Stop::WindowClosed;
                }
                self.drain_input();
                if let Some(touch) = self.input_touch {
                    self.kernel.clear_touch_events();
                    self.kernel.set_touch(touch);
                }
                self.kernel.publish_hid(&mut self.memory);
                if let Some(start) = phase_poll {
                    split_poll += start.elapsed();
                }
            }
            while dumps_done < dumps.len() && frames >= dumps[dumps_done].0 {
                let (frame, address, len) = dumps[dumps_done];
                let bytes = self.memory.peek(address, len as usize).to_vec();
                let path = dump_dir.join(format!("dump-{frame:06}-{address:08X}.raw"));
                match std::fs::write(&path, &bytes) {
                    Ok(()) => eprintln!(
                        "dump: {len:#X} bytes of {address:#010X} at frame {frame} -> {}",
                        path.display()
                    ),
                    Err(error) => eprintln!("dump: {}: {error}", path.display()),
                }
                dumps_done += 1;
            }
            // The guest kernel's timer, which is not the same thing as the running thread
            // giving way: a sleep's deadline passes on the clock, and the kernel wakes the
            // sleeper whether or not the thread holding the machine ever parks. Without
            // this, one thread spinning (the movie pump waiting for its buffers to be
            // taken) holds the machine forever and every sleeper in the title stops with
            // it. The clock is the instruction count, so a deadline is a comparison
            // against `stats.instructions`.
            //
            // A wait can also be satisfied without the clock at all: a service sets an
            // event's flag and the thread sleeping on it is due then. The console's kernel
            // delivers those on its scheduler timer, one millisecond, and re-schedules:
            // that timer is why a thread spinning at full speed still loses the machine.
            // Firing it on every slice instead was measured: f2524 down to f852.
            //
            // `MIRAI_PREEMPT_FROM_FRAME` holds the timer back until the title is up: with it
            // running from the first instruction the boot stops at f108 draws, because a
            // woken frame thread (priority 0x1A) spins on a lock the lower-priority boot
            // thread (0x30) is still filling in, and a spin never gives the machine back.
            if self.reap_timers
                && self.ctx.exit == EXIT_BUDGET
                && self
                    .preempt_from_frame
                    .is_none_or(|from| self.kernel.frames >= from)
            {
                let sched_due = self.next_sched > 0 && self.stats.instructions >= self.next_sched;
                if sched_due {
                    self.next_sched = self.stats.instructions + crate::kernel::SCHED_TICKS;
                }
                let mut woke = false;
                if !self.kernel.waits.is_empty() {
                    let due = sched_due
                        || self
                            .kernel
                            .next_deadline()
                            .is_some_and(|next| next <= self.stats.instructions);
                    if due || (self.ready.is_empty() && self.kernel.has_address_wait()) {
                        self.kernel.ticks = self.stats.instructions;
                        woke = self.wake_ready() > 0;
                    }
                }
                // The timer rotates threads of one priority, which is how a spinner loses
                // the machine. A wake on its own only preempts when the released thread
                // outranks the running one; otherwise it waits for the running thread to
                // give way, the way the console queues it.
                if sched_due {
                    self.preempt_thread(true);
                } else if woke {
                    self.preempt_thread(false);
                }
            }
            // A timer switch between blocks: a thread that keeps the machine past its
            // slice but has not parked (a spin on a lock, say) hands it to the next thread
            // that can run, the way the guest kernel's scheduler does. Parks and exits
            // switch in `after_unwind`, so only a budget exit lands here.
            if self.preempt > 0
                && self
                    .preempt_from_frame
                    .is_none_or(|from| self.kernel.frames >= from)
                && self.ctx.exit == EXIT_BUDGET
                && !self.ready.is_empty()
            {
                self.preempt_left = self.preempt_left.saturating_sub(1);
                if self.preempt_left == 0 {
                    self.preempt_left = self.preempt;
                    self.preempt_thread(true);
                }
            }
            if let Some(thread) = self.pc_hist {
                if self.kernel.frames >= self.pc_hist_from_frame
                    && self.stats.instructions >= self.next_pc_sample
                    && (self.pc_hist_every_thread || self.kernel.current_thread == thread)
                {
                    self.next_pc_sample = self.stats.instructions + 4096;
                    let pc = (self.ctx.r[15] & !1) | self.ctx.thumb as u32;
                    *self
                        .pc_counts
                        .entry((self.kernel.current_thread, pc))
                        .or_insert(0) += 1;
                }
            }
            let at = self.ctx.r[15] | self.ctx.thumb as u32;
            if let Some(spec) = env_text!("MIRAI_POKE_AT") {
                let (when, rest) = spec.split_once(':').unwrap_or(("0", ""));
                let parse =
                    |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0);
                if !self.poked && self.stats.instructions >= parse(when) as u64 {
                    self.poked = true;
                    for pair in rest.split(',') {
                        if let Some((address, value)) = pair.split_once('=') {
                            let (address, value) = (parse(address), parse(value));
                            self.memory.write_u32(0, address, value);
                            eprintln!(
                                "poke_at: [{address:#010X}] = {value:#010X} after {} instructions",
                                self.stats.instructions
                            );
                        }
                    }
                }
            }
            if let Some(spec) = std::env::var_os("MIRAI_SIGNAL_AT") {
                // Test hook: hand one outside signal to an event the guest is waiting on.
                // `MIRAI_SIGNAL_AT=<tick hex>:<handle hex>` fires once, at the first loop
                // top whose tick has reached `tick`.
                let spec = spec.to_string_lossy();
                let parse =
                    |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0);
                if !self.signal_probed {
                    if let Some((when, handle)) = spec.split_once(':') {
                        // the tick is an instruction count, which passes 2^32 a minute into a
                        // boot, so it is read as a 64-bit hex number
                        let when = u64::from_str_radix(when.trim().trim_start_matches("0x"), 16)
                            .unwrap_or(0);
                        if self.stats.instructions >= when {
                            self.signal_probed = true;
                            let handle = parse(handle);
                            let done = self.kernel.force_event(handle, true);
                            eprintln!(
                                "signal_at: [{handle:#06X}] -> signaled={done} after {} instructions",
                                self.stats.instructions
                            );
                        }
                    }
                }
            }
            if let Some(spec) = std::env::var_os("MIRAI_WATCH") {
                // a comma list, so one run can follow every counter of the movie player at once
                let spec = spec.to_string_lossy();
                let watches: Vec<u32> = spec
                    .split(',')
                    .filter_map(|part| {
                        u32::from_str_radix(part.trim().trim_start_matches("0x"), 16).ok()
                    })
                    .collect();
                if self.watch_last.len() != watches.len() {
                    self.watch_last.resize(watches.len(), 0);
                }
                for (slot, &watch) in watches.iter().enumerate() {
                    let value = self.memory.peek(watch, 4);
                    let value = u32::from_le_bytes(value.try_into().unwrap());
                    if value != self.watch_last[slot] {
                        eprintln!(
                            "watch: [{watch:#010X}] {:#010X} -> {value:#010X} at pc={:#010X} thread={thread:#06X}",
                            self.watch_last[slot],
                            self.ctx.r[15],
                            thread = self.kernel.current_thread
                        );
                        for (entry, lr, sp) in self.recent.iter().rev().take(6) {
                            eprintln!(
                                "watch:   came from at={entry:#010X} lr={lr:#010X} sp={sp:#010X}"
                            );
                        }
                        self.watch_last[slot] = value;
                    }
                }
            }
            if env_text!("MIRAI_TRACE_TAIL").is_some() {
                self.recent.push_back((at, self.ctx.r[14], self.ctx.r[13]));
                if self.recent.len() > 96 {
                    self.recent.pop_front();
                }
            }
            if let Some(spec) = env_text!("MIRAI_TAIL_AT") {
                let wanted = u32::from_str_radix(spec.trim_start_matches("0x"), 16).unwrap_or(0);
                if at == wanted && !self.poked {
                    self.poked = true;
                    eprintln!(
                        "tail_at: reached {at:#010X} after {} instructions and {} svcs, last {} blocks:",
                        self.stats.instructions,
                        self.stats.svcs,
                        self.recent.len()
                    );
                    for (entry, lr, sp) in &self.recent {
                        eprintln!("tail_at:   at={entry:#010X} lr={lr:#010X} sp={sp:#010X}");
                    }
                }
            }
            if let Some(spec) = env_text!("MIRAI_TRACE_RANGE") {
                if let Some((lo, hi)) = spec.split_once(':') {
                    let parse =
                        |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0);
                    let (lo, hi) = (parse(lo), parse(hi));
                    if at >= lo && at < hi && hits < 20 {
                        hits += 1;
                        eprintln!(
                            "trace_range: at={at:#010X} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X} r4={:#010X} r5={:#010X} lr={:#010X} sp={:#010X}",
                            self.ctx.r[0], self.ctx.r[1], self.ctx.r[2], self.ctx.r[3], self.ctx.r[4], self.ctx.r[5], self.ctx.r[14], self.ctx.r[13]
                        );
                    }
                }
            }
            if let Some(wanted) = env_text!("MIRAI_TRACE_AT") {
                let wanted = u32::from_str_radix(wanted.trim_start_matches("0x"), 16).unwrap_or(0);
                if at == wanted && self.at_log.len() < 64 {
                    let r = self.ctx.r;
                    let peek = |address: u32| {
                        let bytes = self.memory.peek(address & !3, 4);
                        bytes
                            .iter()
                            .rev()
                            .fold(0u32, |value, byte| (value << 8) | *byte as u32)
                    };
                    let (object, field) = (r[0], r[4]);
                    self.at_log
                        .push((at, object, field, peek(object), peek(field)));
                }
            }
            if let Some(span) = self.calltap {
                let (lo, hi) = span;
                if (lo..=hi).contains(&(self.kernel.frames as u32))
                    && (0x0033_0000..0x0035_0000).contains(&at)
                {
                    let r = self.ctx.r;
                    eprintln!("calltap: f={} at={at:#010X} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X} lr={:#010X}", self.kernel.frames, r[0], r[1], r[2], r[3], r[14]);
                }
            }
            if let Some(wanted) = env_text!("MIRAI_TRACE_CALL") {
                // a comma list, so one run can watch every function of a module at once
                let hit = wanted.split(',').any(|one| {
                    u32::from_str_radix(one.trim().trim_start_matches("0x"), 16).unwrap_or(0) == at
                });
                if hit {
                    eprintln!(
                        "trace_call: f={} at={at:#010X} tick={} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X} r4={:#010X} lr={:#010X} sp={:#010X}",
                        self.kernel.frames, self.stats.instructions, self.ctx.r[0], self.ctx.r[1], self.ctx.r[2], self.ctx.r[3], self.ctx.r[4], self.ctx.r[14], self.ctx.r[13]
                    );
                }
            }
            // MIRAI_SOUND_OBJ=1: at the sound thread's ring-feeder entry, print the stream
            // object's cursor fields. The object is r0; the feeder keeps the ring base at
            // +0x50, the fed count at +0x54 and the block size at +0x5c.
            if at == 0x0034_36F4 && self.kernel.frames >= 24_000 && self.sound_obj_log < 400 {
                self.sound_obj_log += 1;
                let object = self.ctx.r[0];
                let words: Vec<String> = (0x1C..=0x48)
                    .step_by(4)
                    .map(|off| {
                        format!("{off:#04X}={:#010X}", self.memory.read_u32(object + off, 8))
                    })
                    .collect();
                eprintln!(
                    "sound_obj: f={} obj={object:#010X} {} lr={:#010X}",
                    self.kernel.frames,
                    words.join(" "),
                    self.ctx.r[14]
                );
            }
            if at == 0x0033_F0A8 {
                let sp = self.ctx.r[13];
                let o0 = self.memory.read_u32(sp, 8);
                let o1 = self.memory.read_u32(sp + 4, 8);
                let o2 = self.memory.read_u32(sp + 8, 8);
                eprintln!(
                "start_call: f={} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X} sp={sp:#010X} opt0={:#010X} opt1={:#010X} opt2={:#010X}",
                self.kernel.frames, self.ctx.r[0], self.ctx.r[1], self.ctx.r[2], self.ctx.r[3], o0, o1, o2
            );
            }
            if at == 0x0017_70EC && (24_600..=24_660).contains(&self.kernel.frames) {
                let sp = self.ctx.r[13];
                let mut words = Vec::new();
                for step in 0..48u32 {
                    let w = self.memory.read_u32(sp.wrapping_add(step * 4), 8);
                    if (0x0010_0000..0x0044_C000).contains(&w) {
                        words.push(w);
                    }
                }
                eprintln!("gainblk: f={} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X} sp={sp:#010X} stack={:08X?}", self.kernel.frames, self.ctx.r[0], self.ctx.r[1], self.ctx.r[2], self.ctx.r[3], words);
            } // MIRAI_TRACE_REGS=<addr>[,<addr>…]: print every register when the run reaches one
              // of these block entries. `MIRAI_TRACE_CALL` shows r0-r4 only, which is not enough
              // to see the value a later `cmp` in the same block reads.
            if at == 0x0017_9AD4 && (24_600..=24_680).contains(&(self.kernel.frames as u32)) {
                let object = self.ctx.r[0];
                let from = f32::from_bits(self.memory.read_u32(0, object + 4));
                let to = f32::from_bits(self.memory.read_u32(0, object + 8));
                let total = self.memory.read_u32(0, object + 0xC);
                let elapsed = self.memory.read_u32(0, object + 0x10);
                eprintln!("lerp: f={} obj={object:#010X} from={from:.4} to={to:.4} total={total} elapsed={elapsed}", self.kernel.frames);
            }
            if self.trace_regs.contains(&at) && self.trace_regs_log < 200 {
                self.trace_regs_log += 1;
                eprintln!(
                    "trace_regs: at={at:#010X} tick={} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X} r4={:#010X} r5={:#010X} r6={:#010X} r7={:#010X} r8={:#010X} r9={:#010X} r10={:#010X} r11={:#010X} lr={:#010X}",
                    self.stats.instructions, self.ctx.r[0], self.ctx.r[1], self.ctx.r[2], self.ctx.r[3], self.ctx.r[4], self.ctx.r[5], self.ctx.r[6], self.ctx.r[7], self.ctx.r[8], self.ctx.r[9], self.ctx.r[10], self.ctx.r[11], self.ctx.r[14]
                );
            }
            if at == THREAD_RETURN {
                // a thread ran off the end of its entry: that thread is gone, so run the
                // next one; only when there is none does the process stop
                self.retire_thread();
                self.gave_way = false;
                if self.schedule() {
                    continue;
                }
                return Stop::Returned;
            }
            if at == 0 {
                // the top frame returned; nothing left to run
                return Stop::Returned;
            }
            // MIRAI_INTERP_FRAME: once the title has drawn this many frames, hand the rest of
            // the run to the interpreter. Taking over mid-run keeps the boot in generated code
            // (where the interpreter diverges) and still asks the question that matters: does
            // the frame the title builds differ when its own instructions run un-recompiled?
            if let Some(frame) = self.interp_from_frame {
                if self.kernel.frames >= frame {
                    self.interp_from_frame = None;
                    self.interp_all = true;
                    eprintln!(
                        "interp_all: on from frame {} at {} instructions",
                        self.kernel.frames, self.stats.instructions
                    );
                }
            }
            let Some(code) = self.entry_at(at) else {
                self.stats.lookup_misses += 1;
                if self.stats.first_lookup_misses.len() < KEEP {
                    self.stats.first_lookup_misses.push(at);
                }
                // the frontend left no function here. run it instead of unwinding: the
                // interpreter hands back as soon as the pc is code again
                let (end, steps) = self.bridge_run();
                spent += steps as i64;
                self.stats.instructions += steps;
                self.stats.bridged += steps;
                match end {
                    End::Entry => continue,
                    End::Returned => return Stop::Returned,
                    End::Limit => {
                        // interpreting everything never hands back to code, so a stretch
                        // ending on its step limit just starts the next one
                        if self.interp_all {
                            continue;
                        }
                        self.stats.stalls += 1;
                        return Stop::Stalled;
                    }
                    End::Undefined { pc, opcode } => return Stop::Interpret(pc, opcode),
                    End::Halted => return Stop::Unwind,
                    // an svc inside the bridge parked this thread: the machine goes on
                    // with whoever was waiting for it, the same as any other wait
                    End::Parked => {
                        if let Some(stop) = self.after_unwind(&mut spent) {
                            return stop;
                        }
                        continue;
                    }
                }
            };

            self.ctx.budget = slice;
            self.ctx.exit = EXIT_NONE;
            self.ctx.depth = 0;
            self.ctx.stack_limit = recomp_abi::stack_limit();
            self.last_interpret = None;
            if self.hot_on {
                *self
                    .hot
                    .entry((self.kernel.current_thread, at))
                    .or_insert(0) += 1;
            }
            crate::kernel::RUNNING_THREAD.store(
                self.kernel.current_thread,
                std::sync::atomic::Ordering::Relaxed,
            );
            // the last place the run was seen, so a watchdog can name a call that never returns
            PROGRESS.note(
                self.stats.instructions,
                self.kernel.frames,
                self.ctx.r[15],
                self.kernel.current_thread,
            );
            let profile_code_start = if self.profile || split_on {
                Some(std::time::Instant::now())
            } else {
                None
            };
            // safe: `code` is an entry of the library this engine owns, and `ctx` is its
            // own Context; the callbacks reach this engine through `ctx.user`
            unsafe { code(&mut self.ctx) };
            if let Some(code_start) = profile_code_start {
                let done = std::time::Instant::now();
                let code_elapsed = done.duration_since(code_start);
                if split_on {
                    split_code += code_elapsed;
                }
                if self.profile {
                    let host_start = profile_start.unwrap_or(code_start);
                    self.profile_host += code_start.duration_since(host_start);
                    self.profile_code += code_elapsed;
                    self.profile_slices += 1;
                    self.profile_last_code_end = Some(done);
                }
            }
            let used = (slice - self.ctx.budget).max(0) as i64;
            spent += used;
            self.stats.instructions += used as u64;
            if let Some(wanted) = env_text!("MIRAI_TRACE_PC") {
                let wanted = u32::from_str_radix(wanted.trim_start_matches("0x"), 16).unwrap_or(0);
                if (self.ctx.r[15] | self.ctx.thumb as u32) == wanted {
                    hits += 1;
                    if hits == 40 {
                        let r = self.ctx.r;
                        eprintln!(
                            "trace: pc={:#010X} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X} r4={:#010X} r5={:#010X} lr={:#010X} sp={:#010X}",
                            self.ctx.r[15], r[0], r[1], r[2], r[3], r[4], r[5], r[14], r[13]
                        );
                        for base in [r[0], r[4]] {
                            let words = self.memory.peek(base & !3, 0x20);
                            let list: Vec<String> = words
                                .chunks(4)
                                .enumerate()
                                .map(|(i, w)| {
                                    format!(
                                        "+{:02X}={:08X}",
                                        i * 4,
                                        u32::from_le_bytes(w.try_into().unwrap())
                                    )
                                })
                                .collect();
                            eprintln!("trace: [{base:#010X}] {}", list.join(" "));
                        }
                        let stack = self.memory.peek(r[13] & !3, 0x40);
                        let list: Vec<String> = stack
                            .chunks(4)
                            .enumerate()
                            .map(|(i, w)| {
                                format!(
                                    "+{:02X}={:08X}",
                                    i * 4,
                                    u32::from_le_bytes(w.try_into().unwrap())
                                )
                            })
                            .collect();
                        eprintln!("trace: stack {}", list.join(" "));
                    }
                } else {
                    idle = 0;
                }
            }
            if used == 0 {
                idle += 1;
                if idle > IDLE_CALLS {
                    self.stats.stalls += 1;
                    return Stop::Stalled;
                }
            } else {
                idle = 0;
            }

            // a beat every so many instructions, for a run that looks stuck from outside:
            // the numbers say whether the machine is moving and whether it is doing work
            // nobody asked for
            if let Some(beat) = self.beat {
                if self.stats.instructions >= self.next_beat {
                    self.next_beat = self.stats.instructions + beat;
                    eprintln!(
                        "beat: instructions={} frames={} svcs={} swaps={} draws={} vertices={} ticks={} waits={} parked={}",
                        self.stats.instructions,
                        self.kernel.frames,
                        self.stats.svcs,
                        self.kernel.gpu.buffer_swaps,
                        self.kernel.gpu.draw_calls(),
                        self.kernel.gpu.vertices_drawn(),
                        self.kernel.ticks,
                        self.kernel.waits.len(),
                        self.parked.len(),
                    );
                }
            }

            match self.ctx.exit {
                EXIT_NONE => {
                    // returned normally but the guest is still somewhere; the UI loop
                    // would go on, a bare run just checks it moved
                    if used == 0 && (self.ctx.r[15] | self.ctx.thumb as u32) == at {
                        self.stats.stalls += 1;
                        if self.stats.stalls > KEEP as u64 {
                            return Stop::Stalled;
                        }
                    }
                }
                EXIT_BUDGET => {
                    self.stats.budget_exits += 1;
                    // The remaining budget was too small for the next block, so the call
                    // charged nothing and would charge nothing on every retry: stop here
                    // instead of spinning. A block never spans two calls, which is why
                    // this is the only way a budget exit can make no progress.
                    if used == 0 {
                        return Stop::Budget;
                    }
                }
                EXIT_UNWIND => {
                    // a thread gave way: resume the one that was waiting for the machine
                    if let Some(stop) = self.after_unwind(&mut spent) {
                        return stop;
                    }
                    continue;
                }
                // an svc the host runs (v4 code, or one the inline path refused): our
                // callback does not set exit, but a generated answer can, and the pc
                // already points past the instruction
                exit => return Stop::Unexpected(exit),
            }
        }
    }

    /// Whether the library has code for an address asked for with the Thumb bit set. A
    /// table may store the plain address, so an odd one falls back to the even address.
    /// How the machine is laid out: threads asleep on a wait, threads with a context waiting
    /// for the machine, and how many threads still exist.
    pub fn parked_count(&self) -> usize {
        self.parked.len()
    }

    /// Where a sleeping thread gave way, for the report: a wait alone says what it is
    /// blocked on, not what it was in the middle of doing.
    pub fn parked_pc(&self, handle: u32) -> Option<(u32, u32)> {
        self.parked
            .get(&handle)
            .map(|saved| (saved.regs[15], saved.regs[13]))
    }

    pub fn ready_count(&self) -> usize {
        self.ready.len()
    }

    /// When the main thread is stuck in an address arbitration for a long time, keep the call
    /// site before exiting, without changing the wake condition.
    pub fn main_wait_stalled(&self) -> bool {
        self.kernel
            .waits
            .get(&1)
            .is_some_and(|w| w.address.is_some())
            && self
                .parked
                .get(&1)
                .is_some_and(|s| self.kernel.frames.saturating_sub(s.saved_frame) >= 120)
    }

    /// `MIRAI_PC_HIST`: the sampled pc histogram, most sampled first. A slice end is where
    /// a spinning thread is still spinning, so the top entry names its loop.
    pub fn dump_pc_hist(&self) {
        if !self.hot.is_empty() {
            // the dispatch table says which functions ran, which is what a screen that does
            // not react to input has to be compared on: its entry list against a working one
            let mut entries: Vec<((u32, u32), u64)> =
                self.hot.iter().map(|(key, count)| (*key, *count)).collect();
            entries.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
            eprintln!("hot: {} functions", entries.len());
            for ((thread, at), count) in entries.iter() {
                eprintln!("hot: thread={thread:#06X} at={at:#010X} x{count}");
            }
        }
        if self.pc_hist.is_none() {
            return;
        }
        let mut entries: Vec<((u32, u32), u32)> = self
            .pc_counts
            .iter()
            .map(|(key, count)| (*key, *count))
            .collect();
        entries.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let total: u64 = entries.iter().map(|(_, count)| *count as u64).sum();
        eprintln!("pc-hist: {total} samples over {} pcs", entries.len());
        let cap: usize = std::env::var("MIRAI_PC_HIST_ALL")
            .ok()
            .map_or(24, |_| entries.len());
        for ((thread, pc), count) in entries.iter().take(cap) {
            eprintln!("pc-hist: thread={thread:#06X} pc={pc:#010X} x{count}");
        }
    }

    /// `MIRAI_STACK_ALL`: every thread's registers plus the words on its stack that look
    /// like return addresses. A thread asleep on a lock says where it sleeps; the stack
    /// says which function asked it to.
    pub fn dump_thread_stacks(&self) {
        let report = |state: &str, handle: u32, regs: &[u32; 16], tls: u32| {
            let (sp, pc, lr) = (regs[13], regs[15], regs[14]);
            eprintln!(
                "thread {handle:#06X} [{state}]: pc={pc:#010X} lr={lr:#010X} sp={sp:#010X} r0={:#010X} r4={:#010X} tls={tls:#010X}",
                regs[0], regs[4]
            );
            // what the thread is parked on, so "asleep" can be told from "waiting for a
            // handle nobody will ever signal"
            if let Some(wait) = self.kernel.waits.get(&handle) {
                if let Some(saved) = self.parked.get(&handle) {
                    eprintln!(
                        "  parked_at={} waited_frames={}",
                        saved.saved_frame,
                        self.kernel.frames.saturating_sub(saved.saved_frame)
                    );
                }
                let due = match wait.until {
                    Some(until) => format!(
                        "due={until} ticks={} {}",
                        self.kernel.ticks,
                        if until <= self.kernel.ticks {
                            "overdue"
                        } else {
                            "pending"
                        }
                    ),
                    None => "forever".to_string(),
                };
                eprintln!(
                    "  wait: handles={:?} all={} address={:?} {due}",
                    wait.handles
                        .iter()
                        .map(|&handle| format!("{handle:#06X}={}", self.kernel.label(handle)))
                        .collect::<Vec<_>>(),
                    wait.all,
                    wait.address
                );
                // an address wait is decided by the word itself: print where the word stands,
                // so "the signal never came" can be told from "the word moved and nobody
                // signalled"
                if let Some((address, compared)) = wait.address {
                    // For a recursive lock, the next two words are the owner TLS and recursion
                    // depth; other addresses are reported by raw value.
                    let words = self.memory.peek(address, 12);
                    let word = |i: usize| u32::from_le_bytes(words[i..i + 4].try_into().unwrap());
                    eprintln!("  at {address:#010X}: {:#010X} (park if signed < {compared}) +4={:#010X} +8={:#010X}", word(0), word(4), word(8));
                }
            }
            // the main thread is where the frame loop lives, and what its stack holds is the
            // chain of calls that composed the frame: a deeper scan is the only way to see
            // which of them the title went through on this screen
            let depth = if handle == 0x0001 { 0x400 } else { 0x80 };
            let words = self.memory.peek(sp, depth);
            let marks: Vec<String> = words
                .chunks(4)
                .enumerate()
                .filter_map(|(i, word)| {
                    let value = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
                    (0x0010_0000..0x0044_C000)
                        .contains(&value)
                        .then(|| format!("+{:#04X}={value:#010X}", i * 4))
                })
                .collect();
            if !marks.is_empty() {
                eprintln!("  {}", marks.join(" "));
            }
        };
        for (handle, saved) in &self.parked {
            report("asleep", *handle, &saved.regs, saved.tls);
        }
        for saved in &self.ready {
            report("queued", saved.handle, &saved.regs, saved.tls);
        }
        report(
            "running",
            self.kernel.current_thread,
            &self.ctx.r,
            self.ctx.tls,
        );
    }

    /// Every thread the process still has: the ones asleep, the ones queued, and the one
    /// holding the machine unless it is asleep itself. A thread that exited is gone.
    pub fn thread_count(&self) -> usize {
        let running = !self.parked.contains_key(&self.kernel.current_thread);
        self.parked.len() + self.ready.len() + usize::from(running)
    }

    pub fn has_code(&self, address: u32) -> bool {
        self.entry_at(address).is_some()
            || (address & 1 != 0 && self.entry_at(address & !1).is_some())
    }

    /// The generated entry for an address, or none when this run is meant to interpret
    /// everything (`MIRAI_INTERP_ALL`). The recompiler's own output is what a title behaving
    /// differently from the original binary has to be blamed on, so the way to tell a
    /// mistranslation apart from a missing service or a wrong answer is to run the same
    /// guest instructions with no generated code at all.
    fn entry_at(&self, address: u32) -> Option<recomp_abi::Code> {
        if self.interp_all {
            return None;
        }
        self.library.lookup(address)
    }

    /// Bridges a lookup miss where it happened, so the unwind generated code starts can
    /// put the run back at the pc the bridge reached.
    /// svcCreateThread: the new thread becomes Ready and the thread that made it keeps the
    /// machine. This is what the 3DS scheduler does with a thread of equal priority - it
    /// only switches when the running thread waits or ends - and it matters: running the
    /// child inside the creator's svc turns guest locks into deadlocks that never happen on
    /// hardware, because the child takes a lock the creator has not finished releasing.
    fn start_thread(&mut self, spawn: crate::kernel::Spawn) {
        // MIRAI_SPAWN: one line per thread the title creates, with the frame and the
        // instruction count, so a task that starts late can be tied to what asked for it.
        if std::env::var_os("MIRAI_SPAWN").is_some() {
            let word = |offset: u32| {
                let bytes = self.memory.peek(spawn.arg.wrapping_add(offset), 4);
                bytes
                    .iter()
                    .rev()
                    .fold(0u32, |value, byte| (value << 8) | *byte as u32)
            };
            eprintln!(
                "spawn: f{} after={} handle={:#06X} entry={:#010X} arg={:#010X} body={:#010X} b4={:#010X} from_pc={:#010X}",
                self.kernel.frames, self.stats.instructions, spawn.handle, spawn.entry, spawn.arg,
                word(4), word(0), self.ctx.r[15]
            );
        }
        if std::env::var_os("MIRAI_THREAD_TRACE").is_some() {
            let word = |offset: u32| {
                let bytes = self.memory.peek(spawn.arg.wrapping_add(offset), 4);
                bytes
                    .iter()
                    .rev()
                    .fold(0u32, |value, byte| (value << 8) | *byte as u32)
            };
            eprintln!(
                "thread_create: handle={:#06X} prio={:#04X} entry={:#010X} arg={:#010X} stack={:#010X} from={:#010X} body={:#010X} b0={:#010X} b4={:#010X} b8={:#010X}",
                spawn.handle, spawn.priority, spawn.entry, spawn.arg, spawn.stack_top, self.ctx.r[15],
                word(4), word(0), word(8), word(0xC)
            );
        }
        let mut regs = [0u32; 16];
        regs[0] = spawn.arg;
        regs[13] = spawn.stack_top;
        regs[14] = THREAD_RETURN;
        regs[15] = spawn.entry & !1;
        self.ready.push_back(Saved {
            regs,
            thumb: spawn.entry & 1 != 0,
            tls: spawn.tls,
            // a fresh thread gets a clean FPU file: the kernel hands it the context it built
            // for the entry, and nothing of the creator's FPU survives that
            vfp: [0; 32],
            fpscr: 0,
            flags: [0; 6],
            handle: spawn.handle,
            saved_frame: self.kernel.frames,
        });
    }

    /// svcExitThread, or a thread that ran off its entry: the context it was using is gone.
    /// The run loop hands the machine to the next thread from `schedule`.
    fn retire_thread(&mut self) {
        let handle = self.kernel.current_thread;
        if std::env::var_os("MIRAI_THREAD_TRACE").is_some() {
            eprintln!(
                "thread_exit: handle={:#06X} pc={:#010X} sp={:#010X}",
                handle, self.ctx.r[15], self.ctx.r[13]
            );
        }
        // the thread is gone for good: nothing may park or resume it again, and whatever it
        // still held goes back to the machine. A handle number is reused after the close that
        // follows an exit, so a mutex left "owned" by it would silently belong to the next
        // thread to draw that number.
        self.kernel.release_thread(handle);
        self.kernel.drop_deferred(handle);
        self.parked.remove(&handle);
        self.ready.retain(|saved| saved.handle != handle);
        self.gave_way = true;
        self.ctx.exit = EXIT_UNWIND;
    }

    /// a thread asked to wait: keep its context so a signal or the clock can bring it back,
    /// and let the rest of the machine run. `waits` remembers what would wake it.
    fn park_thread(&mut self, handle: u32, wait: crate::kernel::Wait) {
        // `MIRAI_THREAD_ONLY`: only this thread's park and wake lines, so one thread's
        // sleep-and-poll loop can be read without the rest of the machine in the way
        let only = Self::thread_only();
        if std::env::var_os("MIRAI_PARK").is_some()
            && (self.kernel.waits.len() < 4 || only == Some(handle))
        {
            eprintln!(
                "park: thread {handle:#06X} tick={} pc={:#010X} thumb={} lr={:#010X} sp={:#010X} handles={:?} until={:?} address={:?}",
                self.stats.instructions,
                self.ctx.r[15],
                self.ctx.thumb,
                self.ctx.r[14],
                self.ctx.r[13],
                wait.handles.iter().map(|h| format!("{h:#06X}")).collect::<Vec<_>>(),
                wait.until,
                wait.address
            );
        }
        self.kernel.waits.insert(handle, wait);
        self.parked.insert(
            handle,
            Saved {
                regs: self.ctx.r,
                thumb: self.ctx.thumb != 0,
                tls: self.ctx.tls,
                vfp: *self.vfp,
                fpscr: *self.fpscr,
                flags: [
                    self.ctx.n,
                    self.ctx.z,
                    self.ctx.c,
                    self.ctx.v,
                    self.ctx.q,
                    self.ctx.ge,
                ],
                handle,
                saved_frame: self.kernel.frames,
            },
        );
        self.gave_way = true;
        self.ctx.exit = EXIT_UNWIND;
    }

    /// `MIRAI_THREAD_ONLY=<hex>`: restrict the park and wake lines to one thread, so a
    /// single sleep-and-poll loop can be read on its own
    fn thread_only() -> Option<u32> {
        let text = std::env::var_os("MIRAI_THREAD_ONLY")?;
        u32::from_str_radix(text.to_string_lossy().trim().trim_start_matches("0x"), 16).ok()
    }

    /// The thread that gives way is done with the machine, so pick the next one to run:
    /// a thread that is already runnable, or one a signal has just released, or - when the
    /// machine is only sleeping - the thread whose deadline the clock reaches next. Loads
    /// that thread's context and says whether there was one; `false` means nothing can run.
    fn schedule(&mut self) -> bool {
        if std::env::var_os("MIRAI_THREAD_TRACE").is_some() {
            eprintln!(
                "schedule: from={:#06X} pc={:#010X} ready={} parked={:?}",
                self.kernel.current_thread,
                self.ctx.r[15],
                self.ready.len(),
                self.parked
                    .keys()
                    .map(|h| format!("{h:#06X}"))
                    .collect::<Vec<_>>()
            );
        }
        if self.resume_ready() {
            return true;
        }
        self.wake_ready();
        if self.resume_ready() {
            return true;
        }
        self.advance_clock() && self.resume_ready()
    }

    /// A thread gave way: hand the machine to the next thread that can run, or move the
    /// clock on when the machine is only sleeping. `None` means the run carries on; a stop
    /// comes back when nothing can go on.
    fn after_unwind(&mut self, spent: &mut i64) -> Option<Stop> {
        if self.gave_way {
            self.gave_way = false;
            if self.schedule() {
                return None;
            }
        }
        // A lookup miss inside the call was bridged: the pc already points at code the
        // library has, so the run goes on instead of stopping at a hole that was filled
        // while the stack was still real.
        if self.bridge_here {
            self.bridge_here = false;
            *spent += self.bridge_paid as i64;
            self.bridge_paid = 0;
            return None;
        }
        if let Some(end) = self.bridge_failed.take() {
            return Some(match end {
                End::Returned => Stop::Returned,
                End::Limit => Stop::Stalled,
                End::Undefined { pc, opcode } => Stop::Interpret(pc, opcode),
                End::Halted | End::Parked | End::Entry => Stop::Unwind,
            });
        }
        if std::env::var_os("MIRAI_UNWIND_INFO").is_some() {
            let here = &self.ctx as *const _ as usize;
            eprintln!(
                "unwind_info: pc={:#010X} thumb={} stack_limit={:#X} here={:#X} depth={:#X}",
                self.ctx.r[15],
                self.ctx.thumb,
                self.ctx.stack_limit,
                here,
                self.ctx.stack_limit.wrapping_sub(here)
            );
        }
        // the interpret callback records the instruction it refused, so the stop says
        // which one instead of a bare unwind
        if let Some((address, opcode)) = self.last_interpret.take() {
            return Some(Stop::Interpret(address, opcode));
        }
        Some(Stop::Unwind)
    }

    /// Resumes every parked thread whose wait a signal or the clock has satisfied, and puts
    /// the svc's answer into the context it was parked on. Each wait is consumed as it is
    /// taken, so one arbitrate SIGNAL cannot wake more threads than it released.
    fn wake_ready(&mut self) -> usize {
        let mut resumed = 0usize;
        if self.kernel.waits.is_empty() {
            return 0;
        }
        let ticks = self.kernel.ticks;
        let parked: Vec<u32> = self.kernel.waits.keys().copied().collect();
        for handle in parked {
            let Some(wait) = self.kernel.waits.get(&handle).cloned() else {
                continue;
            };
            // An address wait is a futex: the guest compares the word before it sleeps and
            // again after it wakes, so the word is the truth. Its unlock path can be a plain
            // strex with no arbitrate SIGNAL behind it, and then nothing would ever release
            // this thread; read the word here instead of trusting a signal that may never
            // come. Waking one time too many only costs the guest a comparison — but a
            // machine that still has a thread to run must not read it, or every unlock looks
            // like a release to every waiter and the lock convoy never quiets down.
            if self.ready.is_empty() {
                if let Some((address, value)) = wait.address {
                    let word = self.memory.peek(address, 4);
                    let word = i32::from_le_bytes(word.try_into().unwrap_or([0; 4]));
                    if word >= value {
                        self.kernel.release_address(address);
                    }
                }
            }
            let Some(ready) = self.kernel.satisfied(&wait, ticks) else {
                continue;
            };
            self.kernel.waits.remove(&handle);
            let Some(mut saved) = self.parked.remove(&handle) else {
                if std::env::var_os("MIRAI_WAKE").is_some() {
                    eprintln!("wake_lost: handle={handle:#06X} satisfied but no parked context");
                }
                continue;
            };
            let (result, index, events) = self.kernel.take(&wait, ready);
            if IMMEDIATE.load(std::sync::atomic::Ordering::Relaxed) {
                // the old behaviour, kept for A/B: the event is cleared at the signal's end
                self.kernel.clear_events(events);
            } else {
                for event in &events {
                    // held until this thread's context is loaded, so no second waiter is handed
                    // a signal that is already spent
                    self.kernel.claimed_events.insert(*event);
                    if std::env::var_os("MIRAI_CLAIM").is_some() {
                        eprintln!(
                            "claim: f{} thread={handle:#06X} event={event:#06X} waits={:?}",
                            self.kernel.frames,
                            wait.handles
                                .iter()
                                .map(|h| format!("{h:#06X}"))
                                .collect::<Vec<_>>()
                        );
                    }
                }
                if !events.is_empty() {
                    self.kernel.deferred_events.insert(handle, events);
                }
            }
            if std::env::var_os("MIRAI_WAKE").is_some()
                && Self::thread_only().is_none_or(|only| only == handle)
            {
                eprintln!(
                    "wake: handle={handle:#06X} at tick {ticks} handles={:?} r0={result:#010X}",
                    wait.handles
                        .iter()
                        .map(|h| format!("{h:#06X}"))
                        .collect::<Vec<_>>()
                );
            }
            saved.regs[0] = result;
            saved.regs[1] = index;
            self.ready.push_back(saved);
            resumed += 1;
        }
        resumed
    }

    /// Hands the machine to another ready thread between blocks. The console switches at
    /// once when the ready thread outranks the running one, and its millisecond timer also
    /// rotates threads that share a priority so a spin cannot hold the machine forever.
    /// `rotate` is that timer's turn, and it only ever rotates among equals: handing the
    /// machine to a thread of worse priority at a tick is not what the console does, and it
    /// splits one thread's frame into two passes with another thread's work in between —
    /// which is what put a clear between a video frame and the copy that presents it.
    fn preempt_thread(&mut self, rotate: bool) {
        // Test hook for the exclusive-monitor question: our LDREX/STREX state lives in the
        // thread's own context, so a switch between LDREX and STREX keeps a monitor alive that
        // the console would have cleared when the other thread stored. Holding the machine
        // still while a monitor is open tells us whether that window is what corrupts the
        // guest's counters.
        if self.ctx.exclusive != 0 && std::env::var_os("MIRAI_PREEMPT_EXCL").is_some() {
            return;
        }
        let Some(index) = self.next_ready() else {
            return;
        };
        let next = self.ready[index].handle;
        let next_priority = self.kernel.priority(next);
        let current_priority = self.kernel.priority(self.kernel.current_thread);
        let allowed = match next_priority.cmp(&current_priority) {
            // a thread that outranks the running one takes the machine at once
            std::cmp::Ordering::Less => true,
            // the timer's round robin, among threads that share a priority
            std::cmp::Ordering::Equal => {
                rotate || ROTATE_ALL.load(std::sync::atomic::Ordering::Relaxed)
            }
            std::cmp::Ordering::Greater => {
                rotate && ROTATE_ALL.load(std::sync::atomic::Ordering::Relaxed)
            }
        };
        if !allowed {
            return;
        }
        self.enqueue_current();
        self.schedule();
    }

    fn enqueue_current(&mut self) {
        let saved = Saved {
            regs: self.ctx.r,
            thumb: self.ctx.thumb != 0,
            tls: self.ctx.tls,
            vfp: *self.vfp,
            fpscr: *self.fpscr,
            flags: [
                self.ctx.n,
                self.ctx.z,
                self.ctx.c,
                self.ctx.v,
                self.ctx.q,
                self.ctx.ge,
            ],
            handle: self.kernel.current_thread,
            saved_frame: self.kernel.frames,
        };
        self.ready.push_back(saved);
    }

    /// The thread the console would run next: the lowest priority number, and among equals
    /// the one that has been ready longest.
    fn next_ready(&self) -> Option<usize> {
        let mut best: Option<(usize, i32)> = None;
        for (index, saved) in self.ready.iter().enumerate() {
            let priority = self.kernel.priority(saved.handle);
            if best.is_none_or(|(_, best_priority)| priority < best_priority) {
                best = Some((index, priority));
            }
        }
        best.map(|(index, _)| index)
    }

    /// Runs a woken thread when the machine has switched away from everything else.
    fn resume_ready(&mut self) -> bool {
        match self.next_ready().and_then(|index| self.ready.remove(index)) {
            Some(saved) => {
                self.pending = Some(saved);
                self.kernel.current_thread = saved.handle;
                self.resume_pending()
            }
            None => false,
        }
    }

    /// Nothing is runnable: with a deadline pending, move the clock to it instead of
    /// spinning. Returns whether that woke anything.
    fn advance_clock(&mut self) -> bool {
        let info = std::env::var_os("MIRAI_CLOCK_INFO").is_some();
        // A jump can land on a frame boundary that hands the GPU its interrupt instead of
        // waking a waiter, so keep stepping while deadlines keep coming.
        for _ in 0..FRAME_STEPS {
            let Some(next) = self.kernel.next_deadline() else {
                if info {
                    eprintln!(
                        "clock: no deadline, ticks={} waits={:?} frames={}",
                        self.kernel.ticks,
                        self.kernel.waits.keys().collect::<Vec<_>>(),
                        self.kernel.frames
                    );
                }
                return false;
            };
            if next <= self.kernel.ticks {
                if info {
                    eprintln!(
                        "clock: nothing to jump to, next={next} ticks={} waits={:?}",
                        self.kernel.ticks,
                        self.kernel.waits.keys().collect::<Vec<_>>()
                    );
                }
                return false;
            }
            self.clock_jumps += 1;
            self.stats.instructions = self.stats.instructions.max(next);
            self.kernel.ticks = next;
            // the same frame step the block loop does, so a boundary reached by jumping
            // behaves like one reached by running
            self.kernel.frame(&mut self.memory);
            self.wake_ready();
            if !self.ready.is_empty() {
                return true;
            }
            if info {
                eprintln!(
                    "clock: jumped to {next} but nobody woke, waits={:?} parked={:?}",
                    self.kernel.waits.keys().collect::<Vec<_>>(),
                    self.parked.keys().collect::<Vec<_>>()
                );
            }
        }
        false
    }

    /// the C frames unwound; if another thread is waiting for the machine, run it.
    fn resume_pending(&mut self) -> bool {
        match self.pending.take() {
            Some(saved) => {
                // the switch has happened: the events this thread was released on are cleared
                // now, not when the signal arrived
                if std::env::var_os("MIRAI_CLAIM").is_some()
                    && self.kernel.deferred_events.contains_key(&saved.handle)
                {
                    eprintln!(
                        "claim: f{} resume thread={:#06X}",
                        self.kernel.frames, saved.handle
                    );
                }
                self.kernel.clear_deferred(saved.handle);
                // On an ARM11 the exclusive monitor lives in the core, and exception entry and
                // return both clear it, so no LDREX reservation ever survives a reschedule
                // (Azahar spells this out in `ThreadManager::SwitchContext`, thread.cpp:152).
                // Our context is reused by every thread, so a reservation left set here would
                // let the *next* thread's STREX succeed on the previous thread's read and
                // silently drop an update — the guest's light locks then hand a lock to two
                // threads at once.
                self.ctx.exclusive = 0;
                if std::env::var_os("MIRAI_THREAD_TRACE").is_some() {
                    eprintln!(
                        "thread_resume: handle={:#06X} pc={:#010X} sp={:#010X} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X}",
                        saved.handle,
                        saved.regs[15],
                        saved.regs[13],
                        saved.regs[0],
                        saved.regs[1],
                        saved.regs[2],
                        saved.regs[3]
                    );
                }
                self.ctx.r = saved.regs;
                self.ctx.thumb = saved.thumb as u8;
                self.ctx.tls = saved.tls;
                self.vfp.copy_from_slice(&saved.vfp);
                *self.fpscr = saved.fpscr;
                [
                    self.ctx.n,
                    self.ctx.z,
                    self.ctx.c,
                    self.ctx.v,
                    self.ctx.q,
                    self.ctx.ge,
                ] = saved.flags;
                self.ctx.exit = EXIT_NONE;
                true
            }
            None => false,
        }
    }

    fn bridge_at_miss(&mut self) {
        let (end, steps) = self.bridge_run();
        self.stats.bridged += steps;
        self.bridge_paid += steps;
        match end {
            End::Entry => self.bridge_here = true,
            // the stretch parked this thread partway: the svc already set the scheduler
            // up, so there is no hole to report and the run goes on with another thread
            End::Parked => {}
            other => self.bridge_failed = Some(other),
        }
    }

    /// Runs instructions the library has no code for, one at a time, until the pc is an
    /// entry it does know. Gives back why it stopped and what it paid.
    fn bridge_run(&mut self) -> (End, u64) {
        self.stats.bridges += 1;
        let start = self.ctx.r[15] | self.ctx.thumb as u32;
        if self.stats.first_bridges.len() < KEEP {
            self.stats.first_bridges.push(start);
        }
        if std::env::var_os("MIRAI_BRIDGE").is_some() {
            eprintln!(
                "bridge: enter {start:#010X} after {} instructions",
                self.stats.instructions
            );
        }
        self.bridge
            .enter(&self.ctx.r, self.ctx.thumb != 0, self.ctx.tls);
        let mut steps = 0u64;
        let end = loop {
            let pc = self.bridge.pc();
            let key = pc | self.bridge.thumb() as u32;
            if self.has_code(key) {
                break End::Entry;
            }
            if pc == 0 {
                break End::Returned;
            }
            if steps >= interp::LIMIT {
                break End::Limit;
            }
            if let Some((start, end)) = self.trace_span {
                if (start..end).contains(&pc) && self.trace_left > 0 {
                    self.trace_left -= 1;
                    let r = self.bridge.regs();
                    eprintln!(
                        "span {pc:#010X} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X} \
                         r4={:#010X} r5={:#010X} r6={:#010X} r7={:#010X} sp={:#010X} lr={:#010X}",
                        r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7], r[13], r[14]
                    );
                }
            }
            let (exit, _at) = self.bridge.step(&mut self.memory);
            steps += 1;
            match exit {
                None => {}
                // the guest ran an svc inside the stretch: the host runs it where it
                // stands, the same dispatch generated code gets, then the stretch goes on
                Some(Exit::Supervisor(number)) => {
                    self.ctx.r = self.bridge.regs();
                    self.ctx.thumb = self.bridge.thumb() as u8;
                    self.svc(number);
                    if self.ctx.exit != EXIT_NONE {
                        break End::Parked;
                    }
                    self.bridge.resume(self.ctx.r, self.ctx.thumb != 0);
                }
                Some(Exit::Undefined { pc, opcode }) => break End::Undefined { pc, opcode },
                Some(Exit::Breakpoint { .. }) | Some(Exit::Halted) => break End::Halted,
                Some(Exit::Timeout) => {}
            }
        };
        // an svc already put the live registers back in the context; otherwise the
        // interpreter's are the ones the run goes on with
        let (regs, thumb) = self.bridge.leave();
        if self.ctx.exit == EXIT_NONE {
            self.ctx.r = regs;
            self.ctx.thumb = thumb as u8;
        }
        if std::env::var_os("MIRAI_BRIDGE").is_some() {
            eprintln!(
                "bridge: leave {:#010X} after {steps} instructions",
                self.ctx.r[15]
            );
        }
        (end, steps)
    }

    pub fn svc(&mut self, number: u32) {
        let started = if self.profile {
            Some(std::time::Instant::now())
        } else {
            None
        };
        self.svc_inner(number);
        if let Some(started) = started {
            let spent = started.elapsed();
            self.profile_svc += spent;
            self.profile_svcs += 1;
            *self
                .profile_svc_time
                .entry(number)
                .or_insert(std::time::Duration::ZERO) += spent;
        }
    }

    fn svc_inner(&mut self, number: u32) {
        self.stats.svcs += 1;
        let first = !self.stats.svc_numbers.contains_key(&number);
        *self.stats.svc_numbers.entry(number).or_default() += 1;
        if number == 0x3C && !self.recent.is_empty() {
            // svcBreak: the path into it says more than the break itself, and the recompiled
            // code reaches it by tail branch, so lr is not the caller
            eprintln!("break_path: {} blocks before the break:", self.recent.len());
            for (entry, lr, sp) in self.recent.iter().rev().take(16) {
                eprintln!("break_path:   at={entry:#010X} lr={lr:#010X} sp={sp:#010X}");
            }
        }
        if first && self.stats.first_svcs.len() < KEEP {
            self.stats.first_svcs.push((self.ctx.r[15], number));
        }
        let traced = std::env::var_os("MIRAI_SVC_TRACE").is_some_and(|text| {
            text.to_string_lossy().split(',').any(|item| {
                u32::from_str_radix(item.trim().trim_start_matches("0x"), 16)
                    .is_ok_and(|want| want == number)
            })
        });
        if (first && std::env::var_os("MIRAI_SVC_ARGS").is_some()) || traced {
            if std::env::var_os("MIRAI_SVC_TRACE").is_some() {
                let mut depth = self.ctx.r[13];
                let mut frames = Vec::new();
                for _ in 0..48 {
                    let word = self.memory.peek(depth, 4);
                    if word.len() != 4 {
                        break;
                    }
                    let candidate = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
                    if (0x0010_0000..0x0044_C000).contains(&candidate) {
                        frames.push(format!("{candidate:#010X}"));
                    }
                    depth = depth.wrapping_add(4);
                }
                eprintln!("svc_frames: {number:#04X} {}", frames.join(" "));
            }
            let r = self.ctx.r;
            let stack = self.memory.peek(r[13], 32);
            let words: Vec<String> = stack
                .chunks(4)
                .enumerate()
                .map(|(i, word)| {
                    format!(
                        "[sp+{:02X}]={:08X}",
                        i * 4,
                        u32::from_le_bytes([word[0], word[1], word[2], word[3]])
                    )
                })
                .collect();
            eprintln!(
                "svc_args: {number:#04X} pc={:#010X} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X} lr={:#010X} sp={:#010X} tls={:#010X} cmdbuf={:#010X} {}",
                r[15], r[0], r[1], r[2], r[3], r[14], r[13], self.ctx.tls,
                self.memory.peek(self.ctx.tls + 0x80, 4).iter().rev().fold(0u32, |v, b| (v << 8) | *b as u32),
                words.join(" ")
            );
        }
        let arb_signal = number == 0x22 && self.ctx.r[2] == 0;
        self.kernel
            .dispatch(&mut self.ctx, &mut self.memory, number, &self.stats);
        if let Some(spawn) = self.kernel.spawns.pop() {
            self.start_thread(spawn);
        }
        if self.kernel.exited.take().is_some() {
            self.retire_thread();
        }
        if let Some((handle, wait)) = self.kernel.blocked.take() {
            self.park_thread(handle, wait);
        }
        // a signal, a released mutex or a passed deadline may have woken someone
        let woke = self.wake_ready();
        // A low-priority thread may immediately reacquire the lock after releasing it; it must
        // not wait until the time slice ends to switch. Return to the host loop first, then
        // resume the woken thread, so the current context is not replaced inside the SVC callback.
        if arb_signal
            && woke > 0
            && !self.gave_way
            && self.next_ready().is_some_and(|i| {
                self.kernel.priority(self.ready[i].handle)
                    < self.kernel.priority(self.kernel.current_thread)
            })
        {
            self.enqueue_current();
            self.gave_way = true;
            self.ctx.exit = EXIT_UNWIND;
        }
        if traced {
            eprintln!(
                "svc_result: {number:#04X} r0={:#010X} r1={:#010X}",
                self.ctx.r[0], self.ctx.r[1]
            );
            if std::env::var_os("MIRAI_SVC_CALLEE").is_some() {
                let r = self.ctx.r;
                eprintln!(
                    "callee: r4={:#010X} r5={:#010X} r6={:#010X} r7={:#010X} r8={:#010X} r9={:#010X} r10={:#010X} r11={:#010X}",
                    r[4], r[5], r[6], r[7], r[8], r[9], r[10], r[11]
                );
                for base in [r[4], r[8], r[2], 0x2E0AF4] {
                    let words = self.memory.peek(base & !3, 0x20);
                    let list: Vec<String> = words
                        .chunks(4)
                        .enumerate()
                        .map(|(i, w)| {
                            format!(
                                "+{:02X}={:08X}",
                                i * 4,
                                u32::from_le_bytes(w.try_into().unwrap())
                            )
                        })
                        .collect();
                    eprintln!("callee: [{base:#010X}] {}", list.join(" "));
                }
            }
        }
    }
}

/// The one `Host` handed to every `Context`. The callbacks take their state from
/// `Context::user`, so they need no globals of their own.
static HOST: Host = Host {
    read8,
    read16,
    read32,
    write8,
    write16,
    write32,
    interpret,
    lookup,
    svc,
    hook,
};

/// # Safety
/// `ctx` must be a Context this engine handed out; the callbacks are only called by
/// generated code running under `Engine::run`.
unsafe fn engine_of<'a>(ctx: *mut Context) -> &'a mut Engine {
    // safe by the contract above: `user` is the engine that owns this Context
    unsafe { &mut *((*ctx).user as *mut Engine) }
}

/// Trace instrument: `MIRAI_TRACE_WRITE=<addr>:<len>` logs guest writes into a
/// window, with the writing pc, so a lock word can be traced back to its writer. With
/// `MIRAI_TRACE_WRITE_REGS=1` it also prints r0 to r3, which is how the *source* of a copied
#[allow(clippy::too_many_arguments)] // the values one traced store carries: ABI registers plus the store itself
fn trace_write(
    frames: u64,
    pc: u32,
    thread: u32,
    lr: u32,
    address: u32,
    len: u32,
    value: u64,
    regs: [u32; 4],
) {
    // The environment is read once: a traced page calls this on every store.
    static SPEC: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    // A traced page calls this on every store, so the window is also limited in time:
    // MIRAI_TRACE_WRITE_FROM / _TO hold the first and last frame that are reported.
    static WINDOW: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    let (from, to) = *WINDOW.get_or_init(|| {
        let parse = |name: &str, fallback: u64| {
            std::env::var(name)
                .ok()
                .and_then(|text| text.trim().parse::<u64>().ok())
                .unwrap_or(fallback)
        };
        (
            parse("MIRAI_TRACE_WRITE_FROM", 0),
            parse("MIRAI_TRACE_WRITE_TO", u64::MAX),
        )
    });
    if frames < from || frames > to {
        return;
    }
    let Some((base, size)) = *SPEC.get_or_init(|| {
        let text = std::env::var_os("MIRAI_TRACE_WRITE")?;
        let text = text.to_string_lossy().into_owned();
        let parse = |part: &str| u32::from_str_radix(part.trim().trim_start_matches("0x"), 16).ok();
        let (base, size) = text.split_once(':')?;
        Some((parse(base)?, parse(size)?))
    }) else {
        return;
    };
    if address >= base && address + len <= base + size {
        if regs_enabled() {
            eprintln!(
                "trace_write: f={frames} pc={pc:#010X} thread={thread:#06X} lr={lr:#010X} addr={address:#010X} len={len} value={value:#X} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X}",
                regs[0], regs[1], regs[2], regs[3]
            );
        } else {
            eprintln!(
                "trace_write: f={frames} pc={pc:#010X} thread={thread:#06X} lr={lr:#010X} addr={address:#010X} len={len} value={value:#X}"
            );
        }
    }
}

/// `MIRAI_TRACE_VALUE=<hex>[,...]` with `MIRAI_TRACE_VALUE_MASK=<hex>`: log the stores whose
/// value carries those bits, whichever address they land on. The input path is invisible from
/// the guest's side — a title that reads the touch entry and still does nothing looks the same
/// as one that never saw it — so the question "did the touch reach the SDK's held keys at all"
/// is answered by storing a value nothing else in the title holds and looking for it.
fn value_store(frames: u64, pc: u32, thread: u32, address: u32, len: u32, value: u64) {
    static WANT: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    static MASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    static SEEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let want = WANT.get_or_init(|| {
        std::env::var("MIRAI_TRACE_VALUE")
            .ok()
            .map(|text| {
                text.split(',')
                    .filter_map(|part| {
                        u32::from_str_radix(part.trim().trim_start_matches("0x"), 16).ok()
                    })
                    .collect::<Vec<u32>>()
            })
            .unwrap_or_default()
    });
    if want.is_empty() {
        return;
    }
    let mask = *MASK.get_or_init(|| {
        std::env::var("MIRAI_TRACE_VALUE_MASK")
            .ok()
            .and_then(|text| u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok())
            .unwrap_or(0xFFFF_FFFF)
    });
    let limit = *LIMIT.get_or_init(|| {
        std::env::var("MIRAI_TRACE_VALUE_LIMIT")
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(40)
    });
    let small = (value as u32) & mask;
    if !want.iter().any(|pattern| pattern & mask == small) {
        return;
    }
    let seen = SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if seen < limit {
        eprintln!(
            "value_store: f{frames} pc={pc:#010X} thread={thread:#06X} addr={address:#010X} len={len} value={value:#X}"
        );
    }
}

// The Context's raw pointers are into this same engine (its page tables, its vfp array,
// its `user` self-reference). Moving the Box to the guest thread moves only the Box, so
// every pointer still lands where it did; the guest is one thread, and nothing else
// touches the engine while it runs.
unsafe impl Send for Engine {}

unsafe extern "C" fn read8(ctx: *mut Context, address: u32) -> u8 {
    let engine = unsafe { engine_of(ctx) };
    let pc = engine.ctx.r[15];
    engine.memory.read_u8(pc, address)
}

unsafe extern "C" fn read16(ctx: *mut Context, address: u32) -> u16 {
    let engine = unsafe { engine_of(ctx) };
    let pc = engine.ctx.r[15];
    engine.memory.read_u16(pc, address)
}

unsafe extern "C" fn read32(ctx: *mut Context, address: u32) -> u32 {
    let engine = unsafe { engine_of(ctx) };
    let pc = engine.ctx.r[15];
    let value = engine.memory.read_u32(pc, address);
    engine.frame_rate.read(pc, engine.ctx.r[14], address, value)
}

unsafe extern "C" fn write8(ctx: *mut Context, address: u32, value: u8) {
    let engine = unsafe { engine_of(ctx) };
    let pc = engine.ctx.r[15];
    trace_write(
        engine.kernel.frames,
        pc,
        engine.kernel.current_thread,
        engine.ctx.r[14],
        address,
        1,
        value as u64,
        [
            engine.ctx.r[0],
            engine.ctx.r[1],
            engine.ctx.r[2],
            engine.ctx.r[3],
        ],
    );
    value_store(
        engine.kernel.frames,
        pc,
        engine.kernel.current_thread,
        address,
        1,
        value as u64,
    );
    engine.memory.write_u8(pc, address, value);
}

unsafe extern "C" fn write16(ctx: *mut Context, address: u32, value: u16) {
    let engine = unsafe { engine_of(ctx) };
    let pc = engine.ctx.r[15];
    trace_write(
        engine.kernel.frames,
        pc,
        engine.kernel.current_thread,
        engine.ctx.r[14],
        address,
        2,
        value as u64,
        [
            engine.ctx.r[0],
            engine.ctx.r[1],
            engine.ctx.r[2],
            engine.ctx.r[3],
        ],
    );
    value_store(
        engine.kernel.frames,
        pc,
        engine.kernel.current_thread,
        address,
        2,
        value as u64,
    );
    engine.memory.write_u16(pc, address, value);
}

/// Called by the compile-time overrides in `overrides/`, which stand in front of the
/// guest functions the host cares about and then tail-call the generated body.
unsafe extern "C" fn hook(ctx: *mut Context, address: u32) {
    let engine = unsafe { engine_of(ctx) };
    if engine.frame_rate_hook(address) {
        return;
    }
    // A start entry names its slot in r1; the slot's first word is the voice it holds.
    let voice = if address == 0x0033F34C {
        engine.memory.read_u32(engine.ctx.r[15], engine.ctx.r[1])
    } else {
        0
    };
    // The engine's voice volume setter takes the new level in s0; the host mirrors the
    // value the title computed instead of deriving one from the archive.
    let volume = if address == 0x0026CBE0 {
        let bits = unsafe { *engine.ctx.vfp };
        if std::env::var_os("MIRAI_VOLUME_LOG").is_some() {
            eprintln!(
                "volume-setter: f{} voice={:#010X} s0={bits:#010X} ({})",
                engine.kernel.frames,
                engine.ctx.r[0],
                f32::from_bits(bits)
            );
        }
        f32::from_bits(bits)
    } else {
        0.0
    };
    engine
        .kernel
        .on_hook(&engine.ctx, address, voice, volume, &mut engine.memory);
}

unsafe extern "C" fn write32(ctx: *mut Context, address: u32, value: u32) {
    let engine = unsafe { engine_of(ctx) };
    let pc = engine.ctx.r[15];
    // A voice slot changes only when a sound starts or stops; that store is where the
    // engine says which channel plays, so the host learns it there.
    if (0x0080_7E94..0x0080_7ED0).contains(&address) {
        engine
            .kernel
            .on_voice_store(address, value, &mut engine.memory);
    }
    trace_write(
        engine.kernel.frames,
        pc,
        engine.kernel.current_thread,
        engine.ctx.r[14],
        address,
        4,
        value as u64,
        [
            engine.ctx.r[0],
            engine.ctx.r[1],
            engine.ctx.r[2],
            engine.ctx.r[3],
        ],
    );
    value_store(
        engine.kernel.frames,
        pc,
        engine.kernel.current_thread,
        address,
        4,
        value as u64,
    );
    engine.memory.write_u32(pc, address, value);
}
/// There is no fallback interpreter; recording the address and unwinding is the honest
/// answer: the run stops where the frontend left a hole instead of pretending.
unsafe extern "C" fn interpret(ctx: *mut Context, address: u32, opcode: u32) {
    let engine = unsafe { engine_of(ctx) };
    engine.stats.interprets += 1;
    if engine.stats.first_interprets.len() < KEEP {
        engine.stats.first_interprets.push((address, opcode));
    }
    engine.last_interpret = Some((address, opcode));
    // safe: this Context belongs to the engine above
    unsafe { (*ctx).exit = EXIT_UNWIND };
}

unsafe extern "C" fn lookup(ctx: *mut Context, address: u32) -> Option<recomp_abi::Code> {
    let engine = unsafe { engine_of(ctx) };
    if let Some(code) = engine.library.lookup(address) {
        return Some(code);
    }
    // generated code asks with the Thumb bit set; a table may store the plain address
    if address & 1 != 0 {
        if let Some(code) = engine.library.lookup(address & !1) {
            return Some(code);
        }
    }
    engine.stats.lookup_misses += 1;
    if engine.stats.first_lookup_misses.len() < KEEP {
        engine.stats.first_lookup_misses.push(address);
        eprintln!(
            "lookup miss {address:#010X}: r0={:#010X} r4={:#010X} r5={:#010X} lr={:#010X} sp={:#010X}",
            engine.ctx.r[0], engine.ctx.r[4], engine.ctx.r[5], engine.ctx.r[14], engine.ctx.r[13]
        );
    }
    // the frontend left no code here: run it now, with the stack and registers still the
    // ones the missing function was called with, and let the caller's unwind put the run
    // back at whatever pc the bridge reached
    engine.bridge_at_miss();
    None
}

/// svc callback: pass the number to the engine, which counts it and dispatches it to the
/// kernel.
unsafe extern "C" fn svc(ctx: *mut Context, number: u32) {
    let engine = unsafe { engine_of(ctx) };
    engine.svc(number);
}
/// The console's button bit for a name, as the HID bit numbers read (`A` is bit 0), so the
/// command file names buttons the way the console's own documentation does.
fn button(name: &str) -> Option<u32> {
    let bit = match name.to_ascii_lowercase().as_str() {
        "a" => 0,
        "b" => 1,
        "select" => 2,
        "start" => 3,
        "right" => 4,
        "left" => 5,
        "up" => 6,
        "down" => 7,
        "r" => 8,
        "l" => 9,
        "x" => 10,
        "y" => 11,
        _ => return name.parse::<u32>().ok().filter(|bit| *bit < 32),
    };
    Some(bit)
}

/// `MIRAI_PACE` paces a run without a window too, so a timing experiment measures the
/// console's own 59.83 Hz budget instead of a fast-forward.
fn forced_pace() -> bool {
    std::env::var_os("MIRAI_PACE").is_some()
}

/// Whether traced stores also print the argument registers (read once).
fn regs_enabled() -> bool {
    static REGS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *REGS.get_or_init(|| std::env::var_os("MIRAI_TRACE_WRITE_REGS").is_some())
}
/// Short waits need millisecond timer precision; otherwise one oversleep drains the low-latency
/// queue.
#[cfg(windows)]
fn raise_timer_resolution() {
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(period: u32) -> u32;
    }
    unsafe {
        timeBeginPeriod(1);
    }
}

#[cfg(not(windows))]
fn raise_timer_resolution() {}

/// One-shot: the process asks for a 1 ms timer once, not on every frame.
fn take_timer_resolution() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(raise_timer_resolution);
}

/// Align the polling instant to this frame's last sample, stepping back by event age. Reverse
/// order leaves one slot for a short press; drags may share one slot. Under overload, merge the
/// earliest state and never push a release into the next frame.
fn edge_ticks<T: Copy>(
    batch: Option<crate::kernel::HidBatch>,
    now: std::time::Instant,
    events: &[(std::time::Instant, T)],
    separate: impl Fn(T, T) -> bool,
) -> Vec<(u64, T)> {
    let Some(b) = batch else {
        // In low-frequency diagnostic mode this frame has no sample points; keep only the final
        // state.
        return events
            .last()
            .map(|&(_, edge)| (0, edge))
            .into_iter()
            .collect();
    };
    let mut result = Vec::with_capacity(events.len());
    let mut limit = b.last;
    let mut reserved = events
        .windows(2)
        .filter(|w| separate(w[0].1, w[1].1))
        .count() as u64;
    for (i, &(at, edge)) in events.iter().enumerate().rev() {
        let age =
            (now.saturating_duration_since(at).as_secs_f64() * crate::kernel::CLOCK_HZ) as u64;
        // A stall may put the whole tap earlier than the oldest sample. As long as it fits in
        // this frame, leave a gap.
        let earliest = b.first + reserved.min((limit - b.first) / b.period) * b.period;
        let tick = b
            .last
            .saturating_sub(age / b.period * b.period)
            .clamp(earliest, limit);
        limit = if i > 0 && separate(events[i - 1].1, edge) {
            reserved -= 1;
            tick.saturating_sub(b.period).max(b.first)
        } else {
            tick
        };
        result.push((tick, edge));
    }
    result.reverse();
    result
}

#[cfg(test)]
mod tests {
    use super::{edge_ticks, AudioKey};
    use std::time::{Duration, Instant};

    const BATCH: crate::kernel::HidBatch = crate::kernel::HidBatch {
        first: 10_000_000,
        last: 13_000_000,
        period: 1_000_000,
    };

    #[test]
    fn a_tap_inside_one_poll_keeps_both_edges() {
        let now = Instant::now();
        let events = [(now, Some(1)), (now, Some(2)), (now, None)];
        let ticks = edge_ticks(Some(BATCH), now, &events, |a, b| a.is_some() != b.is_some());
        assert_eq!(ticks[0], (12_000_000, Some(1)));
        assert_eq!(ticks[1], (12_000_000, Some(2)));
        assert_eq!(ticks[2], (BATCH.last, None));
    }

    /// A stall that puts a long spread of edges before one poll clamps them into one frame
    /// instead of running past it, and keeps their order.
    #[test]
    fn edges_far_apart_stay_inside_one_frame() {
        let start = Instant::now();
        let events = [
            (start, Some((1, 1))),
            (start + Duration::from_millis(500), None),
        ];
        let ticks = edge_ticks(Some(BATCH), events[1].0, &events, |a, b| a != b);
        assert_eq!(ticks[0].0, BATCH.first);
        assert_eq!(ticks[1].0, BATCH.last);
        let late = start + Duration::from_secs(1);
        let ticks = edge_ticks(Some(BATCH), late, &events, |a, b| a != b);
        assert_eq!(ticks[1].0 - ticks[0].0, BATCH.period);
    }

    /// The same mapping carries the pad: a press and a release inside one frame keep their
    /// order and stay inside the frame, so the kernel can write one history entry per state.
    #[test]
    fn a_button_tap_inside_one_poll_keeps_both_states() {
        let start = Instant::now();
        let events = [(start, 1u32), (start + Duration::from_millis(8), 0u32)];
        let ticks = edge_ticks(Some(BATCH), events[1].0, &events, |a, b| a != b);
        assert_eq!(ticks, [(11_000_000, 1), (BATCH.last, 0)]);
    }

    #[test]
    fn consecutive_taps_share_a_timestamp_but_not_a_sample() {
        let now = Instant::now();
        let events = [(now, 1), (now, 0), (now, 1), (now, 0)];
        let ticks = edge_ticks(Some(BATCH), now, &events, |a, b| a != b);
        assert_eq!(ticks.len(), 4);
        for (i, &(tick, mask)) in ticks.iter().enumerate() {
            assert_eq!(tick, BATCH.first + i as u64 * BATCH.period);
            assert_eq!(mask, events[i].1);
        }
    }

    /// The audio key decides when to reopen the sound device: only the device and the queue
    /// target matter, with blank device names normalized to the default, while volume and
    /// mute change every frame and are read separately.
    #[test]
    fn audio_key_tracks_only_device_and_queue_target() {
        let default = crate::config::AudioConfig::default();
        let mut quiet = default.clone();
        quiet.volume = 0.25;
        quiet.mute = true;
        assert_eq!(AudioKey::of(&default), AudioKey::of(&quiet));

        for blank in ["", "   ", "\t"] {
            let mut unnamed = default.clone();
            unnamed.device = Some(blank.to_string());
            assert_eq!(
                AudioKey::of(&default),
                AudioKey::of(&unnamed),
                "{blank:?} means the same system default as None"
            );
        }

        let mut named = default.clone();
        named.device = Some("  Speakers (USB Audio)  ".to_string());
        assert_eq!(
            AudioKey::of(&named),
            AudioKey {
                device: Some("Speakers (USB Audio)".to_string()),
                buffer_frames: default.buffer_frames,
            }
        );
        assert_ne!(AudioKey::of(&default), AudioKey::of(&named));

        let mut less_buffered = default.clone();
        less_buffered.buffer_frames = default.buffer_frames.wrapping_add(1);
        assert_ne!(AudioKey::of(&default), AudioKey::of(&less_buffered));
    }
}
