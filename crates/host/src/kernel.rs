//! The kernel: the svc surface libctru actually uses on the way to `main`.
//!
//! Everything here is a real answer, not a counter: handles come from a table, memory
//! comes from the host's page tables, and SendSyncRequest speaks enough of the IPC
//! wire format for `srv:` to hand out sessions. Services past `srv:` answer success
//! with zeroes and record what was asked — the histogram of commands the title sends.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use recomp_abi::Context;

use crate::audio::DspMemoryExt;
use crate::engine::Stats;
use crate::mem::{Memory, PAGE_SIZE};

mod archive;
use archive::Archive;
#[cfg(test)]
mod save_tests;

/// where the application heap starts; svcControlMemory hands out pages from here
pub const HEAP_BASE: u32 = 0x0800_0000;
/// one past the last address the heap may reach (where the shared-memory area begins)
pub const HEAP_LIMIT: u32 = 0x1000_0000;
/// where linear memory starts: the buffers the GPU reads come from here. This used to be
/// 0x1800_0000, which is also VRAM's physical base — a title that writes that base into a GPU
/// register means VRAM, not this heap, and the two cannot share an address
pub const LINEAR_BASE: u32 = 0x2000_0000;
/// one past the last address linear memory may reach
pub const LINEAR_LIMIT: u32 = 0x2800_0000;

/// the first handle the table hands out; low values stay clear of the pseudo-handles
const FIRST_HANDLE: u32 = 0x0100;

/// the result a stub sends for something this host does not serve yet. A made-up module
/// number, so it can never be mistaken for a real FS error: it shows up verbatim in the
/// title's err:f throw and in the command histogram instead of failing later, elsewhere.
const NOT_SERVED: u32 = 0xD8A0_0001;

/// the FS result a console gives for a path that is not there (0xC8804478)
const FS_NOT_FOUND: u32 = 0xC880_4478;
/// the FS result a console gives for an archive value it never handed out (0xC8A0445A)
const FS_ARCHIVE_NOT_MOUNTED: u32 = 0xC8A0_445A;
/// Host read/write failure: Permanent / Internal / FS / generic. Must not be treated as a
/// missing save.
const FS_IO_ERROR: u32 = 0xD960_47FF;
const OPEN_CREATE: u32 = 1 << 2;
const MAX_ARCHIVE_FILE_SIZE: u64 = 0x0100_0000;

#[derive(Debug, Clone)]
enum Object {
    /// the client side of the srv: port
    Port,
    /// a session to a named service
    Session(String),
    Event {
        signaled: bool,
    },
    Mutex {
        owner: u32,
        count: u32,
    },
    Timer,
    Arbiter,
    /// a thread svcCreateThread made; the console schedules the lowest priority number
    /// first, and its millisecond timer rotates threads that share one. A thread object
    /// signals when the thread has exited, which is what a join waits on, so the flag is
    /// shared with every duplicate of the handle instead of copied with it.
    Thread {
        priority: i32,
        exited: std::sync::Arc<std::sync::atomic::AtomicBool>,
    },
    Process,
    /// a session on the RomFS level-3 image: `fs:USER` hands this out for archive 0x3
    /// opened with an all-zero 0xC-byte binary path, and the title then parses the
    /// image itself through `file:FILE` reads
    RomFsImage,
    /// a file inside an archive `fs:USER 0x080C` opened: `fs:USER 0x0802` hands this out,
    /// and the same `file:FILE` commands a RomFS session speaks read and write it
    File {
        archive: u64,
        path: String,
    },
    /// one file of the title's own NCCH, which `fs:USER 0x0803` hands out when the path
    /// names a file rather than the whole image. Its bytes are looked up in the dump each
    /// read: the RomFS tables are small, and a title opens one of these at a time
    RomFsFile {
        path: String,
    },
    /// a memory block `svcCreateMemoryBlock` made, waiting to be mapped somewhere
    MemoryBlock {
        size: u32,
        mapped: Option<u32>,
    },
}

/// `<x>,<y>` in bottom-screen pixels, or `-` for "the screen is not being touched".
fn parse_touch(text: &str) -> Option<(u16, u16)> {
    let text = text.trim();
    if text.is_empty() || text == "-" {
        return None;
    }
    let (x, y) = text.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

/// a short name for one handle's object, for the handle probe
fn object_label(object: &Object) -> String {
    match object {
        Object::Port => "port".to_string(),
        Object::Session(name) => format!("session({name})"),
        Object::Event { signaled } => format!("event(signaled={signaled})"),
        Object::Mutex { owner, count } => format!("mutex(owner={owner} count={count})"),
        Object::Timer => "timer".to_string(),
        Object::Arbiter => "arbiter".to_string(),
        Object::Thread { priority, exited } => format!(
            "thread(prio={priority:#04X} exited={})",
            exited.load(std::sync::atomic::Ordering::Relaxed)
        ),
        Object::Process => "process".to_string(),
        Object::RomFsImage => "romfs".to_string(),
        Object::File { path, .. } => format!("file({path})"),
        Object::RomFsFile { path } => format!("romfs-file({path})"),
        Object::MemoryBlock { size, .. } => format!("memory(size={size})"),
    }
}

/// the RomFS level-3 image, read out of the dump on demand: it is the whole romfs
/// section, 2 GiB on this title, so it is never held in memory
pub struct RomFs {
    title: Arc<ctr_rom::Title>,
    /// where the image starts in the dump
    offset: u64,
    /// how many bytes the image is
    pub length: u64,
}

/// what a read past the image's end looks like: served short, not an error
impl RomFs {
    pub fn new(title: Arc<ctr_rom::Title>, offset: u64, length: u64) -> RomFs {
        RomFs {
            title,
            offset,
            length,
        }
    }

    /// up to `len` bytes at `offset` within the image, `None` when the dump cannot be read
    fn read(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let available = self.length.saturating_sub(offset);
        let len = (len as u64).min(available) as usize;
        if len == 0 {
            return Some(Vec::new());
        }
        self.title.read_at(self.offset + offset, len).ok()
    }
}

/// Probe: the guest thread the host last handed to the library. Traces taken inside
/// generated code (`MIRAI_WWRITE` in `mem.rs`) have no scheduler on their stack, so they read
/// this to say which thread made the store; it is written once per dispatched block.
pub static RUNNING_THREAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The frame boundary the kernel last handed out, so a probe inside `mem.rs` can say *when*
/// something was read instead of only that it was: "the title still reads its input" and "it
/// stopped reading at the frame the room opened" are the same line of text without this.
pub static FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// the GPU's interrupt relay: the title hands GSP an event handle and waits on it once per
/// frame, so this relay is what paces the whole machine
#[derive(Default)]
pub struct Gsp {
    /// the event handle gsp::Gpu 0x0013 registered
    interrupt: Option<u32>,
    /// the tick the next frame boundary lands on
    next_frame: Option<u64>,
    /// the memory block the client maps for its interrupt queue and command ring
    block: Option<u32>,
}

impl Gsp {
    /// whether this handle is the relay event
    fn is_interrupt(&self, handle: u32) -> bool {
        self.interrupt == Some(handle)
    }
}

/// The DSP data-memory addresses the firmware exposes after it initialises, in the order it
/// reports them: the audio firmware's own struct layout (zakuro-core's `dsp::layout`). The
/// title converts each one into process space and then fills it in, so an empty answer leaves
/// its voice table pointing at nothing.
const DSP_STRUCT_ADDRESSES: [u16; 15] = [
    0xBFFF, // frame counter
    0x9E92, // source configurations
    0x8680, // source statuses
    0xA792, // ADPCM coefficients
    0x9430, // DSP configuration
    0x8400, // DSP status
    0x8540, // final samples
    0x9492, // intermediate mix samples
    0x8710, // compressor
    0x8410, // DSP debug
    0xA912, // unknown 10
    0xAA12, // unknown 11
    0xAAD2, // unknown 12
    0xAC52, // unknown 13
    0xAC5C, // unknown 14
];

/// the console's CPU clock: the kernel's tick is one of these, and the LCD, the DSP and every
/// timeout are counted against it, so a run that keeps the console's pace divides by it
pub const CLOCK_HZ: f64 = 268_111_856.0;

/// one frame at the title's 59.83 Hz presentation rate, in the kernel's 268,111,856 Hz ticks
pub const FRAME_TICKS: u64 = 4_481_227;

/// Sample points of this frame not yet handed to the game. First and last are on the same HID
/// clock.
#[derive(Clone, Copy)]
pub struct HidBatch {
    pub first: u64,
    pub last: u64,
    pub period: u64,
}

/// One DSP audio frame: the firmware raises an interrupt every 160 samples, at the audio
/// clock's 32,768 Hz — 4.89 ms (zakuro-core's `CYCLES_PER_AUDIO_FRAME`, same 268,111,856 Hz
/// clock). A driver that expects this interrupt and never gets it parks the boot on its own
/// semaphore event.
const AUDIO_FRAME_TICKS: u64 = 160 * 8192;
/// Where the DSP's data memory shows up in the process: 3dbrew's DSP RAM window. The
/// service's ConvertProcessAddressFromDspDram maps `addr` to `base + addr*2 + 0x40000`.
const DSP_RAM_VADDR: u32 = crate::layout::DSP_RAM_VADDR;

/// The GSP shared block: the kernel maps it at a fixed address, and client 0 owns slot 0
/// of the interrupt queue (3dbrew's GSP shared memory layout, `0x40` bytes per client).
pub const GSP_SHARED_MEMORY: u32 = 0x1000_0000;
/// the block's size: the whole page range `layout` reserves for mappable memory
pub const GSP_SHARED_SIZE: u32 = crate::layout::SHARED_MEMORY_SIZE;
/// what a kernel call answers for a handle no process owns
/// (3dbrew's 0xD8E007F7: "the input handle used with the SVC does not exist in the process
/// handle-table, or the handle kernel object type does not match the type used by the SVC")
const INVALID_HANDLE: u32 = 0xD8E0_07F7;
/// the block a GSP client maps for its interrupt queue and command ring (3dbrew's GSP shared
/// memory: the queue at 0x0, one command ring per client from 0x800)
pub const GSP_BLOCK_SIZE: u32 = 0x1000;
/// the block hid:USER hands the client for the input state. The console's HID shared memory
/// is 0x2B0 bytes of state; a page covers it and keeps the mapping page-aligned
const HID_BLOCK_SIZE: u32 = 0x1000;
/// queue header: index at +0, pending count at +1, overflow flag at +2, ids from +0xC
const GSP_QUEUE_SLOTS: u32 = 0x34;
/// the frame buffer table GSP keeps for each client: one 0x40-byte record per screen at
/// 0x200, each holding a dirty word and two buffer entries of 0x1C bytes from +4 (3dbrew's
/// FrameBufferInfo; a title writes here instead of calling SetBufferSwap)
const FRAMEBUFFER_INFO_BASE: u32 = 0x200;
const FRAMEBUFFER_INFO_SCREEN_STRIDE: u32 = 0x40;
const FRAMEBUFFER_ENTRY_BASE: u32 = 0x04;
const FRAMEBUFFER_ENTRY_STRIDE: u32 = 0x1C;
/// interrupts the relay carries: top and bottom screen vblank, in that order
const INTERRUPT_PDC0: u8 = 2;
const INTERRUPT_PDC1: u8 = 3;

/// the applet manager state APT:A has to remember between calls: the title asked for a lock
/// handle and two events once, and expects the same answers every time it asks again
#[derive(Default)]
pub struct Apt {
    /// the lock handle APT:GetLockHandle handed back
    lock: Option<u32>,
    /// the notification event APT:Initialize hands back
    notify: Option<u32>,
    /// the resume event APT:Initialize hands back
    resume: Option<u32>,
    /// the parameter the applet manager is holding for the title: sender, signal, buffer,
    /// and the object a reply moves to the title (the software keyboard's capture buffer).
    /// APT hands a title a Wakeup parameter as it registers it (`applet_manager.cpp:431`),
    /// and the title's startup sequence reads that parameter before it goes on to present
    /// anything interactive. A host that signals the event but has nothing to hand over
    /// leaves the title's notification handler on its "no parameter" branch.
    parameter: Option<Parameter>,
    /// the applets `APT:A 0x0018` asked to prepare. Is that applet loaded, the title then
    /// asks with `0x0009` before it sends it a parameter, and it asks once a frame until the
    /// answer turns true: the answer is "yes" for an applet that was prepared.
    prepared: BTreeSet<u32>,
    /// the parameter a title sent an applet with `APT:A 0x000C`: who sent it, where to, which
    /// signal, the bytes, and the handle of the memory block the applet works in. This host
    /// answers for the software keyboard itself, so this is the keyboard's start-up config.
    message: Option<Message>,
    /// the notification the applet last posted to the title, which `APT:A 0x000B` takes and
    /// clears (`applet_manager.cpp:524-537`). A title that sent a parameter to an applet waits
    /// on its notification event, and asks what happened with this call before it reads the
    /// parameter the applet left behind.
    notification: u32,
    /// the software keyboard a title is waiting on, while the user types into the window
    keyboard: Option<Keyboard>,
    /// a ReceiveParameter the title made while the keyboard was open and nothing was queued.
    /// The console's APT keeps that call waiting until an applet posts a parameter; answering
    /// "no data" at once lets the title walk away and never read the keyboard's result.
    pending_receive: Option<PendingReceive>,
    /// host event that releases `pending_receive` when the keyboard closes
    receive_event: Option<u32>,
}

/// one queued APT parameter. `object` is cloned out as a fresh handle each time the parameter
/// is answered, the way the console moves the object into the caller's handle table on every
/// `ReceiveParameter`/`GlanceParameter` reply (`apt.cpp:511-535`, `ipc_helpers.h`).
#[derive(Clone, Debug)]
struct Parameter {
    sender: u32,
    signal: u32,
    data: Vec<u8>,
    object: Option<Object>,
}

/// the title's ReceiveParameter call that is waiting for the open software keyboard to close
#[derive(Clone, Debug)]
struct PendingReceive {
    base: u32,
    pc: u32,
    command: u16,
    address: u32,
    wanted: usize,
}

/// The software keyboard this host answers for. A title starts it with its configuration and a
/// block of memory to write the text into (`swkbd.cpp:88-108`), and waits for the applet's
/// parameter until the text is there. The window is this host's keyboard: it collects the
/// characters, and this is what has to survive between the call that started the applet and the
/// keystrokes that finish it.
pub struct Keyboard {
    /// the `SoftwareKeyboardConfig` the title started the applet with, 0x400 bytes
    config: Vec<u8>,
    /// where the text goes: the shared block the title handed over, which it pre-filled with
    /// the name it holds so far at `initial_text_offset`
    block: u32,
    /// what the user has typed so far
    text: String,
}

/// the parameter a title hands a library applet when it starts it (`apt.cpp:811-830`)
pub struct Message {
    pub payload: Vec<u8>,
    /// the handle of the memory block the applet and the title share
    pub object: u32,
}

/// APT's "the parameter queue is empty" result: the title only tests the error bit
/// (`ands r1, r0, #0x80000000` at 0x138600 and 0x1231D8), so the exact number is ours
const APT_NO_PARAMETER: u32 = 0xD8A0_0D01;

/// the applet manager's signal types (`applet_manager.h`, `enum class SignalType`)
const SIGNAL_WAKEUP: u32 = 0x1;
/// a title handing a parameter to an applet it just started
const SIGNAL_REQUEST: u32 = 0x2;
/// an applet answering the title (`applet_manager.h`, `Response`)
const SIGNAL_RESPONSE: u32 = 0x3;
/// the same, as `CloseLibraryApplet` sends it (`applet_manager.h`, `WakeupByExit`)
const SIGNAL_WAKEUP_BY_EXIT: u32 = 0xA;
/// the size of the software keyboard's configuration block, which is also the parameter the
/// applet hands back when it closes (`software_keyboard.h`, `SoftwareKeyboardConfig`)
const KEYBOARD_CONFIG: usize = 0x400;

/// The software keyboard answers the title's Request with a shared capture buffer of the size
/// the title asked for in the first word of the request (`swkbd.cpp:22-45`). The console's
/// shared memory is page-sized; the title asks for 0xE7000 on a name box.
fn capture_block_size(payload: &[u8]) -> u32 {
    let requested = payload.get(..4).map_or(0x1000, |bytes| {
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    });
    requested.clamp(0x1000, 0x0400_0000).saturating_add(0x0FFF) & !0x0FFF
}

/// On first naming, the keyboard config's 0x20 field requires at most 10 UTF-16 code units.
pub(crate) const KEYBOARD_TEXT_LIMIT: usize = 10;

/// the applet ids the software keyboard answers to: the one the applet manager's library table
/// lists for a title that asks for the old keyboard, and the one this title asks for
/// (`applet_manager.h:85` and `:96`)
fn is_software_keyboard(applet: u32) -> bool {
    applet == 0x201 || applet == 0x401
}

/// the Photo Selector library applet: the title opens the photo album with it
const PHOTO_SELECTOR: u32 = 0x404;

/// a word of the software keyboard's config (`applets/swkbd.h:122-168`, 0x400 bytes)
fn config_word(config: &[u8], offset: usize) -> u32 {
    config.get(offset..offset + 4).map_or(0, |bytes| {
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    })
}

fn set_config_word(config: &mut [u8], offset: usize, value: u32) {
    if let Some(bytes) = config.get_mut(offset..offset + 4) {
        bytes.copy_from_slice(&value.to_le_bytes());
    }
}

fn set_config_half(config: &mut [u8], offset: usize, value: u16) {
    if let Some(bytes) = config.get_mut(offset..offset + 2) {
        bytes.copy_from_slice(&value.to_le_bytes());
    }
}

/// how many UTF-16 code units sit at that address before the terminator, up to a page
fn utf16_length(memory: &mut Memory, pc: u32, address: u32) -> usize {
    let mut length = 0;
    while length < 0x800 {
        let at = address.wrapping_add(length as u32 * 2);
        if memory.read_u16(pc, at) == 0 {
            break;
        }
        length += 1;
    }
    length
}

/// the UTF-16 text at that address, as the software keyboard's starting text
fn start_text(memory: &mut Memory, pc: u32, address: u32) -> String {
    let mut units = Vec::new();
    while units.len() < KEYBOARD_TEXT_LIMIT {
        let at = address.wrapping_add(units.len() as u32 * 2);
        let unit = memory.read_u16(pc, at);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16_lossy(&units)
}

/// a thread the guest asked for through svcCreateThread, waiting to be started
#[derive(Debug, Clone, Copy)]
pub struct Spawn {
    pub handle: u32,
    pub tls: u32,
    pub entry: u32,
    pub arg: u32,
    pub stack_top: u32,
    /// svcCreateThread's first argument: the console runs the lowest number first
    pub priority: i32,
}

/// what a parked thread is waiting for. Nothing waiting on a handle and no address is a
/// plain sleep, which only its deadline can end.
#[derive(Debug, Clone)]
pub struct Wait {
    pub handles: Vec<u32>,
    /// svcWaitSynchronizationN's wait_all
    pub all: bool,
    /// the tick a sleep or a timed wait gives up on; `None` waits forever
    pub until: Option<u64>,
    /// an address arbitration: the word the thread sleeps on, and the value it compared
    /// against. Only a SIGNAL on that word (or the deadline of the timed forms) ends it —
    /// the search for "is it ready" is not the kernel's, the guest re-reads the word itself.
    pub address: Option<(u32, i32)>,
}

/// what ended a wait
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ready {
    /// the objects at these indices of `Wait::handles`, all of them taken
    Object(Vec<usize>),
    /// an arbitrate SIGNAL released this thread's address wait
    Signal,
    /// the deadline passed first
    Timeout,
}

/// ticks per millisecond at the kernel's 268,111,856 Hz
const TICKS_PER_MS: u64 = 268_112;

/// The interval the console's kernel runs its scheduler on, in instructions: one
/// millisecond. It delivers the wakes that are already due and re-schedules, so a thread
/// that spins without making any svc still loses the machine every millisecond.
pub const SCHED_TICKS: u64 = TICKS_PER_MS;

/// The priority the loader gives a title's first thread. Nothing in the guest asks for it —
/// handle 1 exists before the first svcCreateThread — so it is assumed, and it only matters
/// where the console compares a created thread against it. The console runs the lowest
/// number first, so 0x30 is below every priority the title asks for (0x18 and 0x2F are the
/// two values the title uses). `MIRAI_MAIN_PRIO` overrides it for an A/B run.
pub const MAIN_PRIORITY: i32 = 0x30;

/// The engine's sound channels: fifteen slot words at `manager + 0x52C`, one per
/// channel. The host mirrors all of them and plays only the music channel.
const CHANNEL_SLOT_BASE: u32 = 0x0080_7E94;

/// A sound the title's engine starts through one of its channels and the host plays.
enum Playable {
    /// A wave sound: one CWAV inside a wave archive, decoded by the host.
    Wave(crate::audio::WaveRef),
    /// A stream file (music, or one of the game's recorded voices).
    Stream(String),
}
/// A stream the host plays for one of the engine's fifteen channels.
/// The engine's start entry names the channel, the sound id and the start position
/// (StartParam milliseconds); the voice the engine publishes in the slot is its "now play".
#[allow(dead_code)]
struct ChannelStream {
    path: String,
    /// the host mixer channel this stream is mixed on: the engine channel itself
    host: usize,
    /// the level the title's own archive entry names for this stream
    gain: f32,
    /// where this file's bytes begin and end in the dump
    absolute_data: u64,
    absolute_end: u64,
    /// the byte offset of the sample data inside the file
    data_offset: usize,
    block_size: usize,
    block_samples: usize,
    channels: usize,
    /// the playback position the engine named, in samples, block-aligned
    engine_start: usize,
    /// the stream file, decoded block by block from the engine's start frame on
    player: Option<crate::stream::Player>,
    started: bool,
    /// the DSP voices the engine turned on for this playback; their disable is this
    /// stream's pause, any other voice's disable is not
    dsp_voices: Vec<usize>,
}

/// A sound the host decoded for one of the engine's channels. The start entry names the
/// sound id; the engine then publishes the voice that plays it, and that store is the
/// game's "now play". Until then the host holds the player here instead of starting early.
struct ChannelSound {
    sound: u32,
    /// The decoded file, taken when the engine publishes the voice.
    player: Option<crate::stream::Player>,
    /// the host audio channel this engine channel's sound is mixed on; engine channel 0
    /// maps to 1 because channel 0 of the mixer belongs to the stream player
    host: usize,
    /// the level the title's own archive entry names for this sound
    gain: f32,
    started: bool,
    /// the DSP voices the driver turned on for this sound
    dsp_voices: Vec<usize>,
    /// the sample the title's file loops back to, when its voice repeats the buffer;
    /// zero when the file names no loop point and the engine repeats the whole buffer
    loop_start: usize,
    /// whether the engine has told us this voice repeats at all; the file's own loop
    /// point stays in force until the engine says otherwise
    engine_looped: bool,
}

pub struct Kernel {
    objects: Vec<Option<Object>>,
    /// every guest range svcControlMemory mapped, so the same pages are never mapped twice
    mapped: Vec<(u32, u32)>,
    /// what a memory block holds before its owner maps it: the software keyboard types into a
    /// block the title has not mapped yet, and the text has to be there when it does
    block_contents: BTreeMap<u32, Vec<u8>>,
    /// where the next heap allocation lands
    heap_top: u32,
    /// where the next linear allocation lands
    linear_top: u32,
    /// threads svcCreateThread made, not started yet
    pub spawns: Vec<Spawn>,
    // The main thread always uses slot 0. A child thread owns a slot from creation to exit,
    // including while queued and sleeping.
    tls_owners: [Option<u32>; crate::layout::TLS_SLOTS],
    /// the handle svcExitThread retired, for the host to switch away from
    pub exited: Option<u32>,
    /// the thread the host is running, so svcExitThread knows who left
    pub current_thread: u32,
    /// the priority of the title's first thread, which no svcCreateThread made
    main_priority: i32,
    /// the thread that asked to wait, and what for: the host parks it
    pub blocked: Option<(u32, Wait)>,
    /// parked threads and what they wait for, so a signal or the clock can wake them
    pub waits: BTreeMap<u32, Wait>,
    /// wakeups owed to an address: what an arbitrate SIGNAL handed to the threads sleeping
    /// on that word, consumed as they are woken
    pub signals: BTreeMap<u32, u32>,
    /// events promised to a woken thread whose context has not been loaded yet. The console
    /// clears an event when the waiting thread is released from its wait, not when the signal
    /// arrives, so a signal that is consumed here before the thread runs lets an unrelated
    /// thread on another core run a frame's worth of work in the gap
    pub claimed_events: BTreeSet<u32>,
    /// thread handle -> events its context still has to clear when it resumes
    pub deferred_events: BTreeMap<u32, Vec<u32>>,
    /// arbitrations this kernel ran, by type
    pub arbitrations: BTreeMap<u32, u64>,
    /// commands the title sent to stubbed services
    /// directory opens the probe has printed, so the listing request is not spammed
    directories_probed: u32,
    pub commands: BTreeMap<(String, u16), u64>,
    /// svcs this kernel does not implement yet, counted once per number
    pub unimplemented: BTreeMap<u32, u64>,
    /// the kernel's clock in tick units (268,111,856 Hz), one tick per guest instruction
    pub ticks: u64,
    /// waits that named a handle this kernel never made (a zero slot in a guest array, or a
    /// service notification that no stub ever sends): these threads park for good
    pub waits_on_nothing: u64,
    /// Waits on one handle, counted only when MIRAI_WAIT1 reports them.
    pub waits_1: u64,
    /// the title's RomFS image, when a dump was loaded: reads from an archive-0x3 session
    /// land here
    pub romfs: Option<RomFs>,
    pub archive_root: Option<std::path::PathBuf>,
    photo_album_requested: bool,
    /// the archives `fs:USER 0x080C` opened, by the 64-bit value handed back
    archives: BTreeMap<u64, Archive>,
    /// the low half of the next archive value: enough to tell two opens of one id apart
    next_archive: u64,
    /// the applet manager handles the title was promised
    pub apt: Apt,
    /// the HID shared memory block and its events, once hid:USER handed them out
    hid_block: Option<u32>,
    hid_events: Vec<u32>,
    /// where the guest mapped that block. The console's hid module writes the pad and touch
    /// history here once a frame; a title reads the block for its input state and waits on
    /// the event to hear that it changed, so a block nobody writes and an event nobody
    /// signals leave its input loop asleep for good.
    hid_address: Option<u32>,
    /// which entry of each history the next update writes
    hid_pad_index: u32,
    hid_touch_index: u32,
    /// the pad state last written, so an entry can carry which bits were added and dropped
    hid_pad_state: u32,
    /// the buttons the host holds down now, as the console's HID bit numbers (A is bit 0)
    hid_pad: u32,
    /// the circle pad the host holds now, in the console's ±150 units
    hid_circle: (i16, i16),
    /// true once a gamepad has reported a stick: a centred stick then has to be written as
    /// centred instead of being left as a field the title has never seen
    hid_circle_active: bool,
    /// which entry of the accelerometer and gyroscope rings the next sample goes in
    hid_accel_index: u32,
    hid_gyro_index: u32,
    /// the accelerometer and gyroscope the gamepad reports, in the console's units
    hid_motion: Option<([i16; 3], [i16; 3])>,
    /// `MIRAI_PAD_AT=<frame>:<hex>;<frame>:<hex>;…`: buttons to press and release by frame, so a
    /// headless run can tell a title that ignores the touch from one that ignores its input
    hid_pad_script: Vec<(u64, u32)>,
    hid_pad_script_at: usize,
    /// `MIRAI_HID_TICK=frames`: stamp the history headers in frame time instead of the
    /// instruction clock the rest of the kernel keeps, to tell whether a title measures how
    /// old a sample is and drops the ones it calls stale
    hid_tick_frames: bool,
    /// `MIRAI_HID_STICK_CENTER=1`: report the analog stick at rest as `0x8080`, which is what
    /// a console sends while nothing moves it, instead of leaving the field zeroed
    hid_stick_centred: bool,
    /// how many times a second the input module rewrites its histories: 234, the console's
    /// rate, unless `MIRAI_HID_HZ` asks for another (60 is the once-a-frame the host used
    /// before, kept for a run that wants to see that difference)
    hid_hz: u64,
    /// the touch the host holds down now, in bottom-screen pixels
    hid_touch: Option<(u16, u16)>,
    /// Touch edges the window saw since the last frame, each with the guest tick it applies
    /// from. A press and its release inside one frame are two entries here; as one final
    /// state they were no touch at all, and a title reading the newest valid sample saw the
    /// tap never happen.
    hid_touch_events: Vec<(u64, Option<(u16, u16)>)>,
    /// Pad masks the window saw at its button edges since the last frame, each with the
    /// guest tick it applies from: a press and its release inside one frame stay two samples,
    /// where the state polled at the frame's end knew only about the release.
    hid_pad_events: Vec<(u64, u32)>,
    /// where the screen was last touched. A console reports a release with the position it was
    /// let go at, not with 0,0: a title that decides which button was tapped on the release
    /// sees every tap land in the corner when this is not kept
    hid_touch_last: (u16, u16),
    /// `MIRAI_TOUCH_AT=<frame>:<x>,<y>;<frame>:-;…`: touches to press and release by frame,
    /// so a headless run can walk past a screen that wants the screen touched
    hid_script: Vec<(u64, Option<(u16, u16)>)>,
    hid_script_at: usize,
    /// when the input module writes its next history entry, on the console's 234 Hz clock
    hid_next: u64,
    /// The frame interrupt has been issued, but this frame's last batch of input can still be
    /// sampled before the game resumes.
    hid_pending: Option<HidBatch>,
    /// the event dsp::DSP hands out as its semaphore event, made once
    dsp_event: Option<u32>,
    /// what the firmware has waiting to be read out of each of its pipes
    dsp_pipes: [Vec<u8>; 8],
    /// the events dsp::DSP 0x0015 registered for the firmware's interrupts, and the
    /// interrupt type and pipe each one belongs to
    dsp_interrupts: Vec<(u16, u16, u32)>,
    /// the semaphore mask dsp::DSP 0x0017 set; the firmware reports it back as satisfied
    dsp_mask: u32,
    /// what dsp::DSP 0x0008 GetSemaphore answers
    dsp_semaphore: u32,
    /// a component is loaded and the firmware is running: its interrupt clock is alive
    dsp_running: bool,
    /// the HLE audio engine: voices and mixer, advanced once per audio frame
    audio: crate::audio::Audio,
    /// The engine's fifteen sound channels, as the title's own start entries describe
    /// them: the frame and sound id (`r2`) of the last start. The host mirrors every
    /// channel, so an effect's start can never be read as the stream's.
    channel_start: [(u64, u32); 16],
    /// The start position the engine's StartParam named for each channel, in
    /// milliseconds (StartParam `word[+8]` when flag bit 0 is set). Playback position
    /// comes from here, not from where the title happens to read the file.
    channel_start_ms: [u32; 16],
    /// Preload the sound archive before opening the output device, looking up stream files and
    /// sound effects by sound id.
    archive: Option<crate::audio::Archive>,
    /// Set when the archive is absent, so a title without one is probed once, not per sound.
    archive_absent: bool,
    /// `MIRAI_HOST_WAVES=0`: leave wave sounds to the DSP emulation (a reference path while
    /// `MIRAI_DSP_RENDER=1` brings the DSP back).
    host_waves: bool,
    /// Per engine channel, the sound its last start entry named, decoded and waiting for
    /// the voice the game publishes.
    channel_sounds: [Option<ChannelSound>; 16],
    /// Per engine channel, a stream the host plays itself: the music player's songs, the
    /// title's theme, the recorded voices. Same start/read/voice rules as the music channel,
    /// but each channel owns its own file and its own start sample.
    channel_streams: [Option<ChannelStream>; 16],
    /// Streams the title's start entry named but the engine has not acted on yet. The
    /// engine processes queued channel commands in its sound update, so the host starts
    /// these there instead of the frame the title queued them.
    pending_streams: Vec<(usize, u32, u32)>,
    /// The level the engine's own setter gave this channel's current sound.
    slot_volume: [Option<f32>; 16],
    /// Whether a hosted stream has seen the engine's driver write its voice gain. Until it
    /// has, the level comes from the setter; after that the driver's own value wins, because
    /// the title fades a stream by rewriting that gain every couple of frames.
    stream_gain_live: [bool; 16],
    /// A level the engine set on a voice object whose channel slot has not published it yet.
    pending_volume: BTreeMap<u32, f32>,
    /// Set when a start entry replaces a stream that was already playing: the engine's
    /// player stays warm and its seek begins at once, with no voice switch to wait for.
    /// Set when the engine's driver enabled a stream voice before its decode landed.
    stream_enable_requested: [bool; 16],
    /// The engine's driver voice index to engine channel map, learned from the driver's
    /// configuration calls (the buffer pointer sits inside that channel's voice object).
    driver_channel: [Option<u8>; 24],
    /// What each slot last held, so a release can be matched to the voice it frees.
    slot_voice: [u32; 16],
    /// the engine slot this host's stream is bound to, once a read has named it.
    stream_slot: u32,
    /// when the last video frame fired, for `MIRAI_FRAME_LOG`
    frame_clock: Option<std::time::Instant>,
    /// the tick the next audio-frame interrupt lands on
    next_audio: Option<u64>,
    /// `MIRAI_SOUND_WATCH`: a read-only view of the title's sound manager, and whether the
    /// baseline was taken yet (the first frame reads whatever initialisation left behind)
    sound_watch: Option<crate::audio::SoundWatch>,
    sound_watch_checked: bool,
    /// the GPU interrupt relay, once the title registers it
    pub gsp: Gsp,
    /// the colour converter the video player drives, once it initialises the service
    pub y2r: crate::y2r::Y2r,
    /// the `cam:u` event handles that are signalled each frame (vsync and received frame).
    /// The buffer error event is not here: a buffer error is never raised, and signalling
    /// it would send a title down its error path. A closed handle is removed, because the
    /// kernel hands the same number out again.
    camera_events: Vec<u32>,
    /// the GPU itself: the GX command ring drains into it, and a frame's picture comes out
    pub gpu: crate::gpu::Gpu,
    /// frame interrupts handed out
    pub frames: u64,
    /// Adjusts only the LCD interrupt interval. The audio clock and input sampling period are
    /// independent of the refresh rate.
    pub display_ticks: u64,
    gain_ticks: u64,
    /// audio-frame interrupts the DSP clock handed out, for the report
    pub audio_interrupts: u64,
    /// WaitSynchronizationN calls, for the MIRAI_WAITN probe
    waits_n: u64,
    /// waits that named the GPU interrupt event: the title's frame pacing, for the report
    pub vsync_waits: u64,
    /// svcBreak calls as (pc, r0, sp): the guest's own failed checks, for the report
    pub breaks: Vec<(u32, u32, u32)>,
    /// `MIRAI_PROFILE`: wall time per (service, command), so a title that spends its frame
    /// inside the services says which one instead of leaving it to the svc numbers
    pub profile: bool,
    pub profile_services: std::collections::BTreeMap<(String, u16), std::time::Duration>,
    /// MIRAI_PROFILE: wall time per GX ring command kind (a command list, a fill, a transfer)
    pub profile_gx: std::collections::BTreeMap<String, std::time::Duration>,
    /// arbitration signals sent per address, for the MIRAI_ARB_SIG probe
    arb_sig_counts: std::collections::HashMap<u32, u32>,
    /// arbitrate calls seen per watched address, for the MIRAI_ARB_ADDR probe
    arb_watch_counts: std::collections::HashMap<u32, u32>,
}

impl Default for Kernel {
    fn default() -> Self {
        Kernel {
            objects: Vec::new(),
            mapped: Vec::new(),
            heap_top: HEAP_BASE,
            linear_top: LINEAR_BASE,
            spawns: Vec::new(),
            tls_owners: [None; crate::layout::TLS_SLOTS],
            exited: None,
            current_thread: 1,
            main_priority: std::env::var("MIRAI_MAIN_PRIO")
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
                .unwrap_or(MAIN_PRIORITY),
            blocked: None,
            waits: BTreeMap::new(),
            signals: BTreeMap::new(),
            claimed_events: BTreeSet::new(),
            deferred_events: BTreeMap::new(),
            arbitrations: BTreeMap::new(),
            commands: BTreeMap::new(),
            directories_probed: 0,
            block_contents: BTreeMap::new(),
            unimplemented: BTreeMap::new(),
            ticks: 0,
            waits_on_nothing: 0,
            waits_1: 0,
            romfs: None,
            archive_root: None,
            photo_album_requested: false,
            archives: BTreeMap::new(),
            next_archive: 1,
            apt: Apt::default(),
            hid_block: None,
            hid_events: Vec::new(),
            hid_address: None,
            hid_pad_index: 0,
            hid_touch_index: 0,
            hid_pad_state: 0,
            hid_tick_frames: std::env::var("MIRAI_HID_TICK")
                .map(|text| text.trim() == "frames")
                .unwrap_or(false),
            hid_stick_centred: std::env::var_os("MIRAI_HID_STICK_CENTER").is_some(),
            hid_hz: std::env::var("MIRAI_HID_HZ")
                .ok()
                .and_then(|text| text.trim().parse::<u64>().ok())
                .filter(|hz| *hz > 0)
                .unwrap_or(234),
            hid_pad: std::env::var("MIRAI_PAD")
                .ok()
                .and_then(|text| u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok())
                .unwrap_or(0),
            hid_circle: (0, 0),
            hid_circle_active: false,
            hid_accel_index: 0,
            hid_gyro_index: 0,
            hid_motion: None,
            hid_pad_script: std::env::var("MIRAI_PAD_AT")
                .map(|text| {
                    let mut script: Vec<(u64, u32)> = text
                        .split(';')
                        .filter_map(|part| {
                            let (frame, rest) = part.trim().split_once(':')?;
                            let bits =
                                u32::from_str_radix(rest.trim().trim_start_matches("0x"), 16)
                                    .ok()?;
                            Some((frame.trim().parse::<u64>().ok()?, bits))
                        })
                        .collect();
                    script.sort_by_key(|(frame, _)| *frame);
                    script
                })
                .unwrap_or_default(),
            hid_pad_script_at: 0,
            hid_touch: std::env::var("MIRAI_TOUCH")
                .ok()
                .and_then(|text| parse_touch(&text)),
            hid_touch_last: (0, 0),
            hid_touch_events: Vec::new(),
            hid_pad_events: Vec::new(),
            hid_next: 0,
            hid_pending: None,
            hid_script: std::env::var("MIRAI_TOUCH_AT")
                .map(|text| {
                    let mut script: Vec<(u64, Option<(u16, u16)>)> = text
                        .split(';')
                        .filter_map(|part| {
                            let (frame, rest) = part.trim().split_once(':')?;
                            Some((frame.trim().parse::<u64>().ok()?, parse_touch(rest)))
                        })
                        .collect();
                    script.sort_by_key(|(frame, _)| *frame);
                    script
                })
                .unwrap_or_default(),
            hid_script_at: 0,
            dsp_event: None,
            dsp_pipes: Default::default(),
            dsp_interrupts: Vec::new(),
            dsp_mask: 0,
            dsp_semaphore: 0,
            dsp_running: false,
            audio: crate::audio::Audio::default(),
            channel_start: [(u64::MAX, 0); 16],
            channel_start_ms: [0; 16],
            archive: None,
            archive_absent: false,
            host_waves: std::env::var_os("MIRAI_HOST_WAVES").is_none_or(|value| value != "0"),
            channel_sounds: Default::default(),
            channel_streams: Default::default(),
            pending_streams: Vec::new(),
            slot_volume: [None; 16],
            stream_gain_live: [false; 16],
            pending_volume: BTreeMap::new(),
            stream_enable_requested: [false; 16],
            driver_channel: [None; 24],
            slot_voice: [0; 16],
            stream_slot: 0,
            frame_clock: None,
            next_audio: None,
            sound_watch: None,
            sound_watch_checked: false,
            gsp: Gsp::default(),
            y2r: crate::y2r::Y2r::default(),
            camera_events: Vec::new(),
            gpu: crate::gpu::Gpu::new(),
            frames: 0,
            display_ticks: FRAME_TICKS,
            gain_ticks: 0,
            audio_interrupts: 0,
            waits_n: 0,
            vsync_waits: 0,
            breaks: Vec::new(),
            arb_sig_counts: std::collections::HashMap::new(),
            arb_watch_counts: std::collections::HashMap::new(),
            profile: std::env::var_os("MIRAI_PROFILE").is_some(),
            profile_services: std::collections::BTreeMap::new(),
            profile_gx: std::collections::BTreeMap::new(),
        }
    }
}

/// the text a path triple names. `fs:USER` spells the triple differently per command
/// (OpenFile: type 4, size 5, pointer 9; CreateFile: pointer 10; OpenArchive: size 3,
/// pointer 5), so the words are the caller's business
fn decode_path(memory: &mut Memory, path_type: u32, size: u32, pointer: u32) -> String {
    let bytes = memory.peek(pointer, (size as usize).min(0x100));
    // fs path types: 1 = empty, 2 = binary, 3 = ASCII, 4 = UTF-16
    if path_type == 4 {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .take_while(|&unit| unit != 0)
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        let text: String = bytes
            .iter()
            .take_while(|&&byte| byte != 0)
            .map(|&byte| {
                if (0x20..0x7F).contains(&byte) {
                    byte as char
                } else {
                    '.'
                }
            })
            .collect();
        text
    }
}

impl Kernel {
    /// One line per live handle, for the handle probes: what the table actually holds.
    pub fn describe(&self) -> String {
        let mut list = Vec::new();
        for (index, slot) in self.objects.iter().enumerate() {
            let Some(object) = slot else { continue };
            let text = match object {
                Object::Port => "port".to_string(),
                Object::Session(name) => format!("session({name})"),
                Object::Event { signaled } => format!("event(signaled={signaled})"),
                Object::Mutex { owner, count } => format!("mutex(owner={owner} count={count})"),
                Object::Timer => "timer".to_string(),
                Object::Arbiter => "arbiter".to_string(),
                Object::Thread { priority, exited } => format!(
                    "thread(prio={priority:#04X} exited={})",
                    exited.load(std::sync::atomic::Ordering::Relaxed)
                ),
                Object::Process => "process".to_string(),
                Object::RomFsImage => "romfs-image".to_string(),
                Object::RomFsFile { path } => format!("romfs-file({path})"),
                Object::File { archive, path } => format!("file({archive:#018X} {path})"),
                Object::MemoryBlock { size, .. } => format!("memory-block({size:#X})"),
            };
            list.push(format!("{:#06X} {text}", FIRST_HANDLE + index as u32));
        }
        list.join(", ")
    }

    /// what one handle is, for the diagnostics that name a parked thread's waits
    pub fn handle_label(&self, handle: u32) -> String {
        self.get(handle)
            .map(object_label)
            .unwrap_or_else(|| "none".to_string())
    }

    /// The priority the console would schedule this thread at: lower runs first. Handle 1 is
    /// the title's first thread and has no object of its own, so it gets `main_priority`.
    pub fn priority(&self, handle: u32) -> i32 {
        match self.get(handle) {
            Some(Object::Thread { priority, .. }) => *priority,
            _ => self.main_priority,
        }
    }

    fn create(&mut self, object: Object) -> u32 {
        let index = self
            .objects
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.objects.len());
        let label = object_label(&object);
        if index == self.objects.len() {
            self.objects.push(Some(object));
        } else {
            self.objects[index] = Some(object);
        }
        let handle = FIRST_HANDLE + index as u32;
        if self.handle_probe() {
            eprintln!(
                "handle: create {handle:#06X} {label} at frame {}",
                self.frames
            );
        }
        handle
    }

    /// the handle probe prints creation, closure and use of every handle while the caller
    /// named a frame window: a guest that keeps using a number we already closed, or one we
    /// handed to a different object, shows up here
    fn handle_probe(&self) -> bool {
        if std::env::var_os("MIRAI_HANDLE").is_none() {
            return false;
        }
        let from = std::env::var("MIRAI_IPC_FROM")
            .ok()
            .and_then(|value| value.parse::<u64>().ok());
        let Some(from) = from else { return false };
        let to = std::env::var("MIRAI_IPC_TO")
            .ok()
            .and_then(|value| value.parse::<u64>().ok());
        self.frames >= from && to.is_none_or(|last| self.frames <= last)
    }

    fn get(&self, handle: u32) -> Option<&Object> {
        self.objects
            .get(handle.checked_sub(FIRST_HANDLE)? as usize)?
            .as_ref()
    }

    /// whether a wait can name this handle: the two special kernel handles the process
    /// may duplicate, or an object still owned by this process. A handle closed by another
    /// thread is not owned, and the console's wait svcs answer it with INVALID_HANDLE.
    fn has_handle(&self, handle: u32) -> bool {
        self.get(handle).is_some() || matches!(handle, 0xFFFF_0000 | 0xFFFF_8000)
    }

    /// a short name for one handle's object, for the thread dump: "asleep on handle 0x104"
    /// says nothing unless the dump also says what that handle is
    pub fn label(&self, handle: u32) -> String {
        self.get(handle)
            .map_or_else(|| "not ours".to_string(), object_label)
    }

    fn get_mut(&mut self, handle: u32) -> Option<&mut Object> {
        self.objects
            .get_mut(handle.checked_sub(FIRST_HANDLE)? as usize)?
            .as_mut()
    }

    /// Hands one release to an address wait, as an arbitrate SIGNAL would. The host calls
    /// this when the word itself has crossed the compare value: the guest re-reads it after
    /// waking, so a release it never asked for only costs one more comparison.
    pub fn release_address(&mut self, address: u32) {
        *self.signals.entry(address).or_default() += 1;
    }

    /// Whether any parked thread waits on an address. Such a wait has no deadline, so a clock
    /// never reports due for it: only reading the word can end it.
    pub fn has_address_wait(&self) -> bool {
        self.waits.values().any(|wait| wait.address.is_some())
    }

    /// Whether a wait is satisfied now, and by what. An empty handle list is a sleep: only
    /// its deadline can end it. A wait on a handle this kernel never made — a zero slot in
    /// a guest array, or a service that never notifies us — simply never becomes ready, so
    /// the thread parks instead of spinning. The wait svcs reject those handles before they
    /// get here; this guard keeps other callers (the scheduler's re-check) from spinning.
    pub fn satisfied(&self, wait: &Wait, ticks: u64) -> Option<Ready> {
        // An address wait is decided by the signal only: the word's own value is the
        // guest's business, and it re-reads it after waking.
        if let Some((address, _)) = wait.address {
            if self.signals.get(&address).copied().unwrap_or(0) > 0 {
                return Some(Ready::Signal);
            }
            return wait
                .until
                .is_some_and(|until| ticks >= until)
                .then_some(Ready::Timeout);
        }
        if wait.handles.is_empty() {
            return wait
                .until
                .is_some_and(|until| ticks >= until)
                .then_some(Ready::Timeout);
        }
        let mut ready = Vec::new();
        for (index, &handle) in wait.handles.iter().enumerate() {
            let can_take = match self.get(handle) {
                // an event already promised to a thread that has not resumed yet is spent:
                // handing it to a second waiter is what lets two threads run one frame at once
                Some(Object::Event { signaled }) => {
                    *signaled && !self.claimed_events.contains(&handle)
                }
                // an unlocked mutex can be taken; a recursive lock held by this thread can
                // be taken again, and a lock held by another thread cannot
                Some(Object::Mutex { owner, .. }) => *owner == 0 || *owner == self.current_thread,
                // a thread object signals when its thread has exited and is never taken
                // back: a second join of the same thread returns at once
                Some(Object::Thread { exited, .. }) => {
                    exited.load(std::sync::atomic::Ordering::Relaxed)
                }
                _ => false,
            };
            if can_take {
                ready.push(index);
                if !wait.all {
                    break;
                }
            } else if wait.all {
                // svcWaitSynchronizationN with waitAll takes nothing until every handle can
                // be taken, so a half-satisfied list parks instead of consuming what it has
                ready.clear();
                break;
            }
        }
        (!ready.is_empty())
            .then_some(Ready::Object(ready))
            .or_else(|| {
                wait.until
                    .is_some_and(|until| ticks >= until)
                    .then_some(Ready::Timeout)
            })
    }

    /// Consumes what ended a wait and returns what the svc answers with, `(r0, r1)`, plus the
    /// events whose signaled flag the released thread still has to clear when its context is
    /// loaded. Mutexes are taken here and now: two threads must never both walk away holding
    /// one. Events are not, because the console clears them at the thread switch, and a thread
    /// that has merely been made runnable has not switched yet.
    pub fn take(&mut self, wait: &Wait, ready: Ready) -> (u32, u32, Vec<u32>) {
        let mut deferred = Vec::new();
        match ready {
            Ready::Signal => {
                if let Some((address, _)) = wait.address {
                    let left = self
                        .signals
                        .get(&address)
                        .copied()
                        .unwrap_or(0)
                        .saturating_sub(1);
                    if left == 0 {
                        self.signals.remove(&address);
                    } else {
                        self.signals.insert(address, left);
                    }
                }
                (0, 0, deferred)
            }
            Ready::Object(indices) => {
                let current = self.current_thread;
                // every handle the wait found ready is taken, the way the console's kernel
                // takes them: an event that stays signaled after its wait returns makes the
                // caller's `wait then handle` loop spin at full speed
                for &index in &indices {
                    let handle = wait.handles[index];
                    match self.get_mut(handle) {
                        Some(Object::Event { .. }) => deferred.push(handle),
                        Some(Object::Mutex { owner, count }) => {
                            *owner = current;
                            *count += 1;
                        }
                        _ => {}
                    }
                }
                (0, indices.first().copied().unwrap_or(0) as u32, deferred)
            }
            // 0x09401BFE is the console's "wait timed out" result. Titles test its low bits
            // to tell a timeout from a real wakeup (for example the AR mode's worker stop
            // poll), so the placeholder 0x09400000 made them take the wrong branch.
            Ready::Timeout => (0x0940_1BFE, 0, deferred),
        }
    }

    /// The released thread's context is live, so the events it was handed are cleared now: this
    /// is the instant the console clears them, and until it happens the signal is spent.
    pub fn clear_deferred(&mut self, handle: u32) {
        let Some(events) = self.deferred_events.remove(&handle) else {
            return;
        };
        self.clear_events(events);
    }

    /// Clears a take's events: the caller either is the thread that took them already, or has
    /// just loaded its context.
    pub fn clear_events(&mut self, events: Vec<u32>) {
        for event in events {
            self.claimed_events.remove(&event);
            if let Some(Object::Event { signaled }) = self.get_mut(event) {
                *signaled = false;
            }
        }
    }

    /// A thread is gone: its promised events go back to whoever can take them, still signaled,
    /// or a wait that leaves the machine with nothing to run would never be satisfied again.
    pub fn drop_deferred(&mut self, handle: u32) {
        if let Some(events) = self.deferred_events.remove(&handle) {
            for event in events {
                self.claimed_events.remove(&event);
            }
        }
    }

    /// The earliest deadline any parked thread is waiting on, for a clock with nothing to run.
    pub fn next_deadline(&self) -> Option<u64> {
        self.waits
            .values()
            .filter_map(|wait| wait.until)
            .chain(self.gsp.next_frame)
            .chain(self.next_audio)
            .min()
    }

    /// One frame interrupt when the clock has reached the next boundary: the GPU thread
    /// wakes, does the frame's work and goes back to waiting. The boundary is a tick count,
    /// so two runs of the same input hand out the same frames at the same instructions.
    ///
    /// The event alone is not enough: the client polls the interrupt queue in the GSP shared
    /// memory and treats an empty queue as "nothing happened", so a relay that only signals
    /// the event leaves the title asleep with its queue lock held. Both vblanks go into the
    /// queue, top screen first, the way the two LCDs finish scanning out.
    ///
    /// The DSP keeps its own clock, four times as fast: every audio frame the firmware
    /// signals its semaphore event and whatever events the driver registered for its
    /// interrupts. `true` when either clock crossed a boundary that the caller may care
    /// about (a parked thread can only be woken by `wake_ready`).
    /// Mirrors the level the engine's driver writes into a stream's DSP voice. The title
    /// fades a stream (the song select preview's fade-in is one) by rewriting that gain
    /// every couple of frames, so the host follows the driver's value instead of the
    /// one-shot setter value it started with.
    /// The level the engine's driver has written into those DSP voices, if it has written
    /// one at all. A voice has three intermediate mixes; the loudest channel is taken
    /// because the title writes the same level into every channel it feeds.
    fn engine_stream_gain(&self, memory: &mut Memory, voices: &[usize]) -> Option<f32> {
        let configurations = self.audio.layout.voices.configurations;
        let mut level = 0.0f32;
        for voice in voices {
            let config = configurations + *voice as u32 * 192;
            let gain = f32::from_bits(memory.read32(config + 0x04));
            level = level.max(gain);
        }
        (level > 0.0).then_some(level)
    }

    /// The driver writes the level it wants into the stream's DSP voice every couple of
    /// frames; that value, not the start setter's, is what the title fades.
    fn follow_stream_gain(&mut self, memory: &mut Memory) {
        for channel in 0..16 {
            let (host, voices) = match self.channel_streams[channel].as_ref() {
                Some(stream) if stream.started && !stream.dsp_voices.is_empty() => {
                    (stream.host, &stream.dsp_voices)
                }
                _ => continue,
            };
            match self.engine_stream_gain(memory, voices) {
                Some(level) => {
                    self.stream_gain_live[channel] = true;
                    let audio = &mut self.audio.channels[host];
                    audio.gain = level;
                    audio.ramp_to = level;
                    audio.ramp_step = 0.0;
                }
                None => {
                    if self.stream_gain_live[channel] {
                        let audio = &mut self.audio.channels[host];
                        audio.gain = 0.0;
                        audio.ramp_to = 0.0;
                        audio.ramp_step = 0.0;
                    }
                }
            }
        }
    }

    /// The setter supplies the base level (+0xB0). The title applies the song's SE
    /// setting separately (+0xA4), after publishing the wave and before mixing it.
    fn follow_wave_gain(&mut self, memory: &mut Memory) {
        for (play, &voice) in self.channel_sounds.iter().zip(&self.slot_voice) {
            let Some(play) = play else { continue };
            if !play.started || voice == 0 || memory.read32(voice + 0x9C) != play.sound {
                continue;
            }
            let scale = f32::from_bits(memory.read32(voice + 0xA4));
            if scale.is_finite() && scale >= 0.0 {
                let out = &mut self.audio.channels[play.host];
                out.gain = play.gain * scale;
                out.ramp_to = out.gain;
                out.ramp_step = 0.0;
            }
        }
    }

    /// Follows the driver's loop flag on a wave: a long-press sound repeats while its
    /// voice repeats, and stops repeating the moment the engine turns the voice off.
    fn follow_channel_sound_loop(&mut self) {
        for channel in 0..16 {
            let (host, voices, loop_start, engine_looped) =
                match self.channel_sounds[channel].as_ref() {
                    Some(play) if play.started && !play.dsp_voices.is_empty() => (
                        play.host,
                        &play.dsp_voices,
                        play.loop_start,
                        play.engine_looped,
                    ),
                    _ => continue,
                };
            let looping = voices.iter().any(|voice| {
                self.audio
                    .voices
                    .voice_loop_state(*voice)
                    .is_some_and(|(enabled, looping)| enabled && looping)
            });
            // The engine's own flag starts or stops repeating. When it never set the flag,
            // the file's loop point (already on the player) stays in force: both are the
            // title's decision, and dropping the file's one would cut a looped sound short.
            let action = if looping && !engine_looped {
                Some(true)
            } else if !looping && engine_looped {
                Some(false)
            } else {
                None
            };
            let Some(started) = action else { continue };
            let Some(player) = self.audio.channels[host].player.as_mut() else {
                continue;
            };
            player.set_loop(if started { Some(loop_start) } else { None });
            if let Some(play) = self.channel_sounds[channel].as_mut() {
                play.engine_looped = started;
            }
            if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
                eprintln!(
                    "wave: f{} ch{} {} repeating at sample {}",
                    self.frames,
                    channel,
                    if started { "started" } else { "stopped" },
                    loop_start
                );
            }
        }
    }

    /// Recompute the next interrupt from the nearest refresh boundary without waiting again for
    /// time already elapsed.
    pub fn set_display_ticks(&mut self, period: u64) {
        if period != self.display_ticks {
            if let Some(next) = &mut self.gsp.next_frame {
                *next = next
                    .saturating_sub(self.display_ticks)
                    .saturating_add(period);
            }
            self.display_ticks = period;
        }
    }

    pub fn frame(&mut self, memory: &mut Memory) -> bool {
        let mut fired = false;
        if let Some(next) = self.gsp.next_frame {
            if self.ticks >= next {
                // A clock jump can cross several frame boundaries in a row; intermediate frames
                // still settle using the state at that time.
                self.publish_hid(memory);
                self.gsp.next_frame = Some(next.saturating_add(self.display_ticks));
                self.frames += 1;
                FRAME.store(self.frames, std::sync::atomic::Ordering::Relaxed);
                if std::env::var_os("MIRAI_FRAME_LOG").is_some()
                    || std::env::var_os("MIRAI_FRAME_LOG_ALL").is_some()
                {
                    let now = std::time::Instant::now();
                    if let Some(last) = self.frame_clock {
                        let elapsed = now.duration_since(last).as_secs_f64() * 1000.0;
                        if std::env::var_os("MIRAI_FRAME_LOG_ALL").is_some()
                            || elapsed > 25.0
                            || elapsed < 10.0
                        {
                            eprintln!(
                                "frame: f{} took {elapsed:.1}ms, stream {}",
                                self.frames,
                                self.audio
                                    .channels
                                    .iter()
                                    .any(|channel| channel.player.is_some())
                            );
                        }
                    }
                    self.frame_clock = Some(now);
                }
                // Every channel is driven by the engine's own start, release and pause
                // entries. Nothing is inferred from file reads or DSP buffers.
                self.follow_stream_gain(memory);
                self.gain_ticks += self.display_ticks;
                if self.gain_ticks >= FRAME_TICKS {
                    self.gain_ticks -= FRAME_TICKS;
                    for channel in 0..self.audio.channels.len() {
                        self.audio.advance_gain(channel);
                    }
                }
                // y2r:u raises its transfer-end interrupt at a conversion's end. A player
                // that enables the interrupt and then waits for the first event before it
                // asks for a conversion would wait forever otherwise, so while the
                // interrupt is on the event is signalled once a frame.
                if self.y2r.transfer_end_interrupt {
                    if let Some(event) = self.y2r.event {
                        if let Some(Object::Event { signaled }) = self.get_mut(event) {
                            *signaled = true;
                        }
                    }
                }
                // cam:u hands out events for vsync and received frames. No camera picture
                // exists here, but an event that never arrives would leave AR mode waiting
                // forever, so both are signalled once a frame. The buffer error event is
                // deliberately not signalled: it would look like a failed capture.
                for index in 0..self.camera_events.len() {
                    let handle = self.camera_events[index];
                    if let Some(Object::Event { signaled }) = self.get_mut(handle) {
                        *signaled = true;
                    }
                }
                if self.gsp.interrupt.is_some() {
                    // the screen takes a new picture at the refresh, not when the title hands it
                    // over: read the frame buffer table before the vblank goes out, so a title that
                    // waits for its picture to be consumed finds the dirty flag cleared
                    self.apply_framebuffer_updates(memory);
                    self.relay_interrupt(memory, INTERRUPT_PDC0);
                    self.relay_interrupt(memory, INTERRUPT_PDC1);
                }
                // advance_clock must decide here whether a thread can wake. The event is still
                // set in place; data is written after throttling and polling finish, and no game
                // instruction in between can read the old value.
                self.begin_hid();
                fired = true;
            }
        }
        if let Some(mut next) = self.next_audio {
            // A guest slice can cross more than one audio frame. Emitting only one per
            // call would drop the frames in between and leave holes in the sound.
            let mut produced = 0;
            // one video frame is about 3.4 audio frames; a larger burst would drain the
            // title's buffer queue before its audio thread can refill it
            while self.ticks >= next && produced < 8 {
                next = next.saturating_add(AUDIO_FRAME_TICKS);
                self.audio_interrupts += 1;
                if self.dsp_running {
                    // Only mixing consumes these states, so there is no need to scan channels on
                    // every CPU slice.
                    self.follow_stream_gain(memory);
                    self.follow_wave_gain(memory);
                    self.follow_channel_sound_loop();
                    let frame = self.audio.tick(memory);
                    self.audio.push(frame);
                    self.signal_dsp();
                }
                produced += 1;
                fired = true;
            }
            // a huge clock jump must not make the next call replay a backlog forever
            if self.ticks >= next {
                next = self.ticks.saturating_add(AUDIO_FRAME_TICKS);
            }
            self.next_audio = Some(next);
        }
        if !self.sound_watch_checked {
            self.sound_watch_checked = true;
            self.sound_watch = crate::audio::SoundWatch::start(memory);
        }
        if let Some(watch) = &mut self.sound_watch {
            watch.observe(memory, self.frames, self.ticks);
        }
        fired
    }

    /// Takes the stereo samples the HLE DSP produced since the last call.
    pub fn take_audio(&mut self) -> Vec<[i16; 2]> {
        self.audio.drain()
    }

    /// Time from the last mix to the current picture boundary that has not yet filled 160
    /// samples.
    pub fn audio_remainder_ms(&self) -> f64 {
        self.next_audio.map_or(0.0, |next| {
            let remaining = next.saturating_sub(self.ticks);
            AUDIO_FRAME_TICKS.saturating_sub(remaining) as f64 * 1000.0 / CLOCK_HZ
        })
    }

    /// One audio frame's worth of DSP interrupts, the way the firmware raises them: the
    /// semaphore mask it was asked for comes back satisfied, its semaphore event is signalled
    /// and so is every interrupt event the driver registered. A driver that reads 0 back after
    /// waking treats the wakeup as spurious and goes straight back to sleep.
    fn signal_dsp(&mut self) {
        self.dsp_semaphore = self.dsp_mask;
        let mut handles = Vec::with_capacity(1 + self.dsp_interrupts.len());
        handles.extend(self.dsp_event.iter().copied());
        handles.extend(self.dsp_interrupts.iter().map(|(_, _, handle)| *handle));
        for handle in handles {
            if let Some(Object::Event { signaled }) = self.get_mut(handle) {
                *signaled = true;
            }
        }
    }

    /// Starts (or restarts) the audio interrupt clock, once the firmware is running.
    fn start_audio_clock(&mut self) {
        if self.dsp_running && self.next_audio.is_none() {
            self.next_audio = Some(self.ticks.saturating_add(AUDIO_FRAME_TICKS));
        }
    }

    /// Takes whatever frame buffer the title wrote into its client record, one per screen.
    /// The record's low byte picks the entry in the pair, the next byte says it changed; the
    /// real GSP clears that byte once it picks the update up, which is what tells a title
    /// its last picture went out.
    fn apply_framebuffer_updates(&mut self, memory: &mut Memory) {
        for screen in 0..2u32 {
            let record =
                GSP_SHARED_MEMORY + FRAMEBUFFER_INFO_BASE + screen * FRAMEBUFFER_INFO_SCREEN_STRIDE;
            let header = memory.read_u32(0, record);
            let index = header & 0xFF;
            if (header >> 8) & 0xFF == 0 {
                continue;
            }
            let entry = record + FRAMEBUFFER_ENTRY_BASE + index * FRAMEBUFFER_ENTRY_STRIDE;
            let left = memory.read_u32(0, entry + 0x04);
            let right = memory.read_u32(0, entry + 0x08);
            let stride = memory.read_u32(0, entry + 0x0C);
            let format = memory.read_u32(0, entry + 0x10);
            self.gpu
                .set_framebuffer(screen, index, left, right, stride, format);
            memory.write_u32(0, record, index);
        }
    }

    /// Puts one interrupt on the relay queue the client polls. Producer side: the entry goes
    /// at `index + count`, the count moves; the reader owns the index.
    fn post_interrupt(&mut self, memory: &mut Memory, interrupt: u8) {
        let queue = GSP_SHARED_MEMORY;
        let index = memory.read_u8(0, queue) as u32;
        let count = memory.read_u8(0, queue + 1) as u32;
        if count >= GSP_QUEUE_SLOTS {
            memory.write_u8(0, queue + 2, 1);
            return;
        }
        let slot = (index + count) % GSP_QUEUE_SLOTS;
        memory.write_u8(0, queue + 0xC + slot, interrupt);
        memory.write_u8(0, queue + 1, (count + 1) as u8);
    }

    fn close(&mut self, handle: u32) -> bool {
        let Some(index) = handle.checked_sub(FIRST_HANDLE).map(|index| index as usize) else {
            return false;
        };
        if self.handle_probe() {
            if let Some(Some(object)) = self.objects.get(index) {
                let label = object_label(object);
                eprintln!(
                    "handle: close {handle:#06X} {label} at frame {}",
                    self.frames
                );
            }
        }
        match self.objects.get_mut(index) {
            Some(slot @ Some(_)) => {
                self.block_contents.remove(&handle);
                // camera events are signalled by handle each frame; a closed handle can be
                // handed out again for any object, and must not be signalled on its behalf
                self.camera_events.retain(|&event| event != handle);
                *slot = None;
                true
            }
            _ => false,
        }
    }

    /// A thread left for good. Its waits go away, and any mutex it still owned is free
    /// again: the kernel keeps the owner as a handle number, and that number is handed to
    /// the next thread, so leaving it set would give a lock to whoever draws the number next.
    pub fn release_thread(&mut self, handle: u32) {
        if let Some(slot) = self.tls_owners.iter_mut().find(|s| **s == Some(handle)) {
            *slot = None;
        }
        // the thread object signals once its thread is gone and stays signaled: a join is a
        // wait on that handle, and a thread that never signals it leaves its joiner asleep
        // for the rest of the run. Signalled here rather than at the ExitThread svc so a
        // thread that simply runs off its entry signals too.
        if let Some(Object::Thread { exited, .. }) = self.get_mut(handle) {
            exited.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.waits.remove(&handle);
        for slot in self.objects.iter_mut().flatten() {
            if let Object::Mutex { owner, count } = slot {
                if *owner == handle {
                    *owner = 0;
                    *count = 0;
                }
            }
        }
    }

    /// maps `size` bytes of zeroed pages at `base` unless that range is already ours
    fn map(&mut self, memory: &mut Memory, base: u32, size: u32) {
        let size = size & !(PAGE_SIZE as u32 - 1);
        if size == 0 {
            return;
        }
        if self
            .mapped
            .iter()
            .any(|&(start, length)| base < start + length && start < base + size)
        {
            return;
        }
        memory.map("heap", base, vec![0u8; size as usize], true);
        self.mapped.push((base, size));
    }

    /// A backtrace the recompiled code can answer without frame pointers: walk the guest's
    /// stack for words that look like return addresses into `.text` and whose preceding
    /// instruction is an ARM `bl`, so the caller chain and the call targets both show.
    fn backtrace(&self, ctx: &Context, memory: &mut Memory) {
        let pc = ctx.r[15];
        let sp = ctx.r[13];
        let mut at = sp;
        let mut found = 0;
        while found < 24 && at.wrapping_sub(sp) < 0x800 {
            let word = memory.read_u32(pc, at);
            if (0x0010_0000..0x0044_C000).contains(&word) {
                let before = memory.read_u32(pc, word.wrapping_sub(4));
                if before & 0x0F00_0000 == 0x0B00_0000 {
                    // bl: lr = address + 4, target = address + 8 + (imm24 << 2)
                    let offset = ((before << 8) as i32) >> 6;
                    let target = word.wrapping_add(4).wrapping_add(offset as u32);
                    eprintln!(
                        "backtrace: sp+{:#04X} return={word:#010X} bl -> {target:#010X}",
                        at - sp
                    );
                    found += 1;
                }
            }
            at = at.wrapping_add(4);
        }
    }

    /// svc entry point: runs the call and leaves its results in r0/r1.
    pub fn dispatch(&mut self, ctx: &mut Context, memory: &mut Memory, number: u32, stats: &Stats) {
        // one tick per retired instruction keeps GetSystemTick deterministic
        self.ticks = stats.instructions;
        match number {
            0x01 => self.control_memory(ctx, memory),
            0x02 => self.query_memory(ctx, memory),
            0x08 => self.create_thread(ctx, memory),
            0x09 => {
                // ExitThread: the host retires this thread and resumes another
                let handle = self.current_thread;
                self.exited = Some(handle);
                ctx.exit = recomp_abi::EXIT_UNWIND;
            }
            0x0A => self.sleep_thread(ctx),
            0x13 => self.create_mutex(ctx, memory),
            0x14 => self.release_mutex(ctx),
            0x17 => self.create_event(ctx, memory, false),
            0x18 => self.signal_event(ctx),
            0x19 => self.clear_event(ctx),
            0x1A => self.create_timer(ctx, memory),
            0x1B..=0x1D => {}
            0x1E => self.create_memory_block(ctx),
            0x1F => self.map_memory_block(ctx, memory),
            0x20 => {
                ctx.r[0] = 0;
            }
            0x21 => self.create_arbiter(ctx, memory),
            0x22 => self.arbitrate(ctx, memory),
            0x23 => {
                self.close(ctx.r[0]);
                ctx.r[0] = 0;
            }
            0x24 => self.wait_synchronization1(ctx),
            0x25 => self.wait_synchronization_n(ctx, memory),
            0x27 => self.duplicate_handle(ctx, memory),
            0x3C => {
                // svcBreak: the guest hit a check that failed. On hardware the process dies;
                // here the run records where and goes on, because the caught check says more
                // than the halt would, and r0 = 0 is what the caller already had
                self.breaks.push((ctx.r[15], ctx.r[0], self.frames as u32));
                eprintln!(
                    "break_regs: r4={:#010X} r5={:#010X} r6={:#010X} r7={:#010X} r8={:#010X} r12={:#010X}",
                    ctx.r[4], ctx.r[5], ctx.r[6], ctx.r[7], ctx.r[8], ctx.r[12]
                );
                let arg = ctx.r[4];
                let object = memory.read_u32(ctx.r[15], arg);
                let method = memory.read_u32(ctx.r[15], object.wrapping_add(8));
                eprintln!(
                    "break_object: arg={arg:#010X} [arg]={object:#010X} [[arg]+8]={method:#010X}"
                );
                self.backtrace(ctx, memory);
                ctx.r[0] = 0;
            }
            0x28 => {
                ctx.r[0] = self.ticks as u32;
                ctx.r[1] = (self.ticks >> 32) as u32;
            }
            0x2B => self.get_process_info(ctx, memory),
            0x2D => self.connect_to_port(ctx, memory),
            0x32 => self.send_sync_request(ctx, memory),
            0x35 => {
                ctx.r[0] = 0;
                ctx.r[1] = 0x1F;
            }
            0x37 => {
                ctx.r[0] = 0;
                ctx.r[1] = 1;
            }
            0x38 => self.get_resource_limit(ctx, memory),
            0x3A => self.get_resource_limit_current_values(ctx, memory),
            0x03 => {
                // ExitProcess: the guest asked to stop, and there is nothing left to run
                ctx.r[0] = 0;
                ctx.exit = recomp_abi::EXIT_UNWIND;
            }
            other => {
                *self.unimplemented.entry(other).or_default() += 1;
                ctx.r[0] = 0;
            }
        }
    }

    // memory

    fn control_memory(&mut self, ctx: &mut Context, memory: &mut Memory) {
        let operation = ctx.r[0];
        let addr0 = ctx.r[1];
        let addr1 = ctx.r[2];
        let size = ctx.r[3];
        let op = operation & 0xF;
        let linear = operation & 0x1_0000 != 0;
        if std::env::var_os("MIRAI_MEM").is_some() {
            // which addresses the title asks for, and which it lets the host pick
            eprintln!(
                "control memory op={op:#X} linear={linear} addr0={addr0:#010X} addr1={addr1:#010X} size={size:#X}"
            );
        }
        if size & (PAGE_SIZE as u32 - 1) != 0 {
            ctx.r[0] = 0xD8_8001;
            return;
        }
        match op {
            // MEMOP_ALLOC
            0x3 => {
                let (base, limit) = if linear {
                    (
                        if addr0 != 0 { addr0 } else { self.linear_top },
                        LINEAR_LIMIT,
                    )
                } else {
                    (if addr0 != 0 { addr0 } else { self.heap_top }, HEAP_LIMIT)
                };
                if base >= limit || size >= limit - base {
                    ctx.r[0] = 0xC8_8001;
                    return;
                }
                self.map(memory, base, size);
                if linear {
                    self.linear_top = self.linear_top.max(base + size);
                } else {
                    self.heap_top = self.heap_top.max(base + size);
                }
                ctx.r[0] = 0;
                ctx.r[1] = base;
            }
            // MEMOP_FREE
            0x1 => {
                ctx.r[0] = 0;
                ctx.r[1] = addr0;
            }
            // MEMOP_RESERVE / MEMOP_PROTECT: nothing to enforce yet
            0x2 | 0x6 => {
                ctx.r[0] = 0;
                ctx.r[1] = addr0;
            }
            // MEMOP_MAP / MEMOP_UNMAP: a fresh zero range is close enough until something aliases
            0x4 => {
                let _ = addr1;
                self.map(memory, addr0, size);
                ctx.r[0] = 0;
                ctx.r[1] = addr0;
            }
            0x5 => {
                ctx.r[0] = 0;
                ctx.r[1] = addr0;
            }
            _ => {
                *self.unimplemented.entry(0x01_0000 | op).or_default() += 1;
                ctx.r[0] = 0;
            }
        }
    }

    fn query_memory(&mut self, ctx: &mut Context, memory: &mut Memory) {
        let address = ctx.r[2];
        let (base, size, writable) = match memory.region_at(address) {
            Some(region) => (
                region.base,
                region.end().saturating_sub(region.base),
                region.writable,
            ),
            None => (0, 0x4000_0000, false),
        };
        ctx.r[0] = 0;
        ctx.r[1] = base;
        ctx.r[2] = size;
        ctx.r[3] = if writable { 3 } else { 1 };
        ctx.r[4] = 1;
        ctx.r[5] = 0;
    }

    // threads

    fn create_thread(&mut self, ctx: &mut Context, memory: &mut Memory) {
        // svcCreateThread's veneer (0x001324D8) leaves the kernel r0 = priority, r1 = entry,
        // r2 = argument, r3 = stack top, r4 = processor id; the thread handle comes back in
        // r1 and the veneer stores it through its own out pointer. [sp+08] = 0x18/0x2F (both
        // valid priorities), [sp+0C] = 0xFFFFFFFE (any core).
        use crate::layout::{TLS_AREA_VADDR, TLS_ENTRY_SIZE, TLS_SLOTS};
        // The game uses TLS addresses to identify recursive-lock owners, and IPC buffers live
        // here too, so a child thread must not inherit the parent's address.
        let Some(slot) = (1..TLS_SLOTS).find(|&i| self.tls_owners[i].is_none()) else {
            ctx.r[0] = 0xD860_07F3;
            ctx.r[1] = 0;
            return;
        };
        let tls = TLS_AREA_VADDR + (slot * TLS_ENTRY_SIZE) as u32;
        for offset in (0..TLS_ENTRY_SIZE).step_by(4) {
            memory.write_u32(ctx.r[15], tls + offset as u32, 0);
        }
        let priority = ctx.r[0] as i32;
        let handle = self.create(Object::Thread {
            priority,
            exited: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        self.tls_owners[slot] = Some(handle);
        self.spawns.push(Spawn {
            handle,
            tls,
            entry: ctx.r[1],
            arg: ctx.r[2],
            stack_top: ctx.r[3],
            priority,
        });
        if std::env::var_os("MIRAI_PRIO").is_some() {
            // the entry the title passes is the trampoline `f_0015B06C`; the function it really
            // runs is the word in the start block: `+4` is the second thing the trampoline
            // calls, and `+0` the one it calls last, so both are printed
            let arg = ctx.r[2];
            let real = if arg != 0 && arg < 0x1000_0000 {
                memory.read_u32(ctx.r[15], arg + 4)
            } else {
                0
            };
            let cleanup = if arg != 0 && arg < 0x1000_0000 {
                memory.read_u32(ctx.r[15], arg)
            } else {
                0
            };
            eprintln!(
                "prio: f{} thread={handle:#06X} priority={priority:#04X} entry={:#010X} from={:#010X} arg={arg:#010X} real={real:#010X} arg3={:#010X} cleanup={cleanup:#010X}",
                self.frames, ctx.r[1], ctx.r[15], memory.read_u32(ctx.r[15], arg + 0xC)
            );
        }
        ctx.r[0] = 0;
        ctx.r[1] = handle;
    }

    // sync objects

    fn create_mutex(&mut self, ctx: &mut Context, memory: &mut Memory) {
        // r1 = whether the mutex starts locked; the veneer stores the handle from r1 itself
        let _ = memory;
        let locked = ctx.r[1] != 0;
        let owner = if locked { self.current_thread } else { 0 };
        let handle = self.create(Object::Mutex {
            owner,
            count: locked as u32,
        });
        ctx.r[0] = 0;
        ctx.r[1] = handle;
    }

    fn mutex_probe(&self, action: &str, handle: u32, lr: u32, pc: u32) {
        let Some(window) = std::env::var_os("MIRAI_MUTEX") else {
            return;
        };
        let window = window.to_string_lossy().to_string();
        let (from, to) = window
            .split_once(':')
            .unwrap_or((window.as_str(), "999999999"));
        let frame = self.frames as u32;
        let from: u32 = from.parse().unwrap_or(0);
        let to: u32 = to.parse().unwrap_or(u32::MAX);
        if frame < from || frame > to {
            return;
        }
        if let Some(Object::Mutex { owner, count }) = self.get(handle) {
            eprintln!("mutex: f{frame} {action} {handle:#06X} owner={owner:#06X} count={count} thread={:#06X} lr={lr:#010X} pc={pc:#010X}", self.current_thread);
        }
    }

    fn release_mutex(&mut self, ctx: &mut Context) {
        self.mutex_probe("release", ctx.r[0], ctx.r[14], ctx.r[15]);
        if let Some(Object::Mutex { owner, count }) = self.get_mut(ctx.r[0]) {
            *owner = 0;
            *count = 0;
        }
        ctx.r[0] = 0;
    }

    fn create_event(&mut self, ctx: &mut Context, memory: &mut Memory, signaled: bool) {
        let _ = memory;
        let handle = self.create(Object::Event { signaled });
        if traced(handle) {
            eprintln!(
                "create: f{} handle={handle:#06X} signaled={signaled} pc={:#010X} lr={:#010X} thread={:#06X}",
                self.frames, ctx.r[15], ctx.r[14], self.current_thread
            );
        }
        ctx.r[0] = 0;
        ctx.r[1] = handle;
    }

    fn signal_event(&mut self, ctx: &mut Context) {
        // `MIRAI_EVENT_TRACE=<0xHANDLE>,...`: who signals a named event, and when. A wait
        // that never ends is told apart from a signal that never comes by watching this
        let hit = traced(ctx.r[0]);
        if hit {
            eprintln!(
                "signal: f{} handle={:#06X} pc={:#010X} lr={:#010X} thread={:#06X}",
                self.frames, ctx.r[0], ctx.r[15], ctx.r[14], self.current_thread
            );
        }
        if let Some(Object::Event { signaled }) = self.get_mut(ctx.r[0]) {
            *signaled = true;
        }
        ctx.r[0] = 0;
    }

    /// Test hook (`MIRAI_SIGNAL_AT`): set one event's signalled state from outside the guest,
    /// so a wait that only a real service would satisfy can be handed exactly one signal.
    /// Test hook (`home` on the input file): hold an applet-manager notification for the
    /// program, the way pressing HOME would. `InquireNotification` hands it out once and clears
    /// it, and a title that writes its save on the way out only does so after it sees one
    /// (`applet_manager.h`, `enum class Notification`: 1 = HomeButtonSingle, 11 = OrderToClose).
    pub fn hold_notification(&mut self, notification: u32) {
        self.apt.notification = notification;
        // A real applet-manager notification signals the event APT:Initialize handed
        // out; without the signal the title's notification thread never wakes to call
        // InquireNotification, and a title that saves on the way out never sees it.
        if let Some(handle) = self.apt.notify {
            if let Some(Object::Event { signaled }) = self.get_mut(handle) {
                *signaled = true;
            }
        }
        if std::env::var_os("MIRAI_APT_TRACE").is_some() {
            eprintln!("apt: notification {notification:#X} queued and notify event signalled");
        }
    }
    pub fn force_event(&mut self, handle: u32, signaled: bool) -> bool {
        match self.get_mut(handle) {
            Some(Object::Event { signaled: slot }) => {
                *slot = signaled;
                true
            }
            _ => false,
        }
    }

    fn clear_event(&mut self, ctx: &mut Context) {
        if traced(ctx.r[0]) {
            eprintln!(
                "clear: f{} handle={:#06X} pc={:#010X} lr={:#010X} thread={:#06X}",
                self.frames, ctx.r[0], ctx.r[15], ctx.r[14], self.current_thread
            );
        }
        if let Some(Object::Event { signaled }) = self.get_mut(ctx.r[0]) {
            *signaled = false;
        }
        ctx.r[0] = 0;
    }

    /// svcSleepThread(nanoseconds): the veneer leaves the 64-bit value in r0:r1, and the
    /// kernel parks the thread until the clock reaches the end of the sleep.
    fn sleep_thread(&mut self, ctx: &mut Context) {
        let nanos = ctx.r[0] as u64 | (ctx.r[1] as u64) << 32;
        let ticks = nanos_to_ticks(nanos);
        ctx.r[0] = 0;
        if ticks == 0 {
            return;
        }
        self.block(
            ctx,
            Wait {
                handles: Vec::new(),
                all: false,
                until: Some(self.ticks.saturating_add(ticks)),
                address: None,
            },
        );
    }

    /// Parks the current thread: the host switches away, and resumes it with the svc's
    /// answer when a signal or the clock ends the wait.
    fn block(&mut self, _ctx: &mut Context, wait: Wait) {
        if wait
            .handles
            .iter()
            .any(|&handle| self.gsp.is_interrupt(handle))
        {
            self.vsync_waits += 1;
            if self.vsync_waits == 1 {
                eprintln!(
                    "waiting_vsync: thread {:#06X} parked on the GPU interrupt event at tick {} ({} frames handed out)",
                    self.current_thread, self.ticks, self.frames
                );
            }
        }
        self.blocked = Some((self.current_thread, wait));
    }

    fn create_timer(&mut self, ctx: &mut Context, memory: &mut Memory) {
        let _ = memory;
        let handle = self.create(Object::Timer);
        ctx.r[0] = 0;
        ctx.r[1] = handle;
    }

    /// svcCreateMemoryBlock: r0/r3 are permissions, r1 is the caller-allocated address, r2 is
    /// the size. The name keyboard shares the caller's buffer directly; only an address of 0
    /// waits for a later mapping.
    fn create_memory_block(&mut self, ctx: &mut Context) {
        let mapped = (ctx.r[1] != 0).then_some(ctx.r[1]);
        let size = ctx.r[2];
        let handle = self.create(Object::MemoryBlock { size, mapped });
        ctx.r[0] = 0;
        ctx.r[1] = handle;
    }

    /// svcMapMemoryBlock(block, addr, my_perm, other_perm): make the block's pages live at
    /// `addr`. Handle 0 is the GSP shared block the kernel itself created before the
    /// process started; `layout` already places it at its fixed address, so this only has
    /// to agree that it is there.
    fn map_memory_block(&mut self, ctx: &mut Context, memory: &mut Memory) {
        let (handle, addr) = (ctx.r[0], ctx.r[1]);
        let size = match self.get(handle) {
            Some(Object::MemoryBlock { size, .. }) => *size,
            None if handle == 0 && addr == GSP_SHARED_MEMORY => GSP_SHARED_SIZE,
            _ => {
                let kind = match self.get(handle) {
                    Some(object) => format!("{object:?}"),
                    None => "nothing this kernel made".to_owned(),
                };
                eprintln!("svcMapMemoryBlock: {handle:#06X} is {kind}, not a memory block");
                *self
                    .unimplemented
                    .entry(0x1F_0000 | handle.min(0xFFFF))
                    .or_default() += 1;
                ctx.r[0] = INVALID_HANDLE;
                return;
            }
        };
        // the GSP block is already there; a guest block is handed to it zeroed, unless the
        // guest has already placed something at that address
        if memory.region_at(addr).is_none() {
            self.map(memory, addr, size);
        }
        // a block the software keyboard typed into before anyone mapped it: the text has to be
        // there now that the title can read it
        if let Some(contents) = self.block_contents.get(&handle) {
            let length = contents.len().min(size as usize);
            memory.write(0, addr, &contents[..length]);
        }
        // remember where it landed: the host keeps the HID block's state, and it can only
        // write it once it knows the address the guest reads it at
        if let Some(Object::MemoryBlock { mapped, .. }) = self.get_mut(handle) {
            *mapped = Some(addr);
        }
        if Some(handle) == self.hid_block {
            self.hid_address = Some(addr);
            // `MIRAI_HID_WATCH`: report every read of the input block, with the frame and the
            // reading pc. The pages are taken out of the fast read table so the callbacks see
            // the loads at all; a title that stops polling its input shows up as "no read
            // since frame N" rather than as a picture that happens not to change.
            if std::env::var_os("MIRAI_HID_WATCH").is_some() {
                memory.slow_reads_at(addr, size);
                crate::mem::watch_hid(addr);
                eprintln!("hid: block mapped at {addr:#010X} size {size:#X} handle {handle:#06X}");
            }
        }
        ctx.r[0] = 0;
    }

    /// svcDuplicateHandle(out, handle): a second handle to the same object, written where
    /// the guest asked for it. Two handle values are the kernel's own: the running thread
    /// and the current process, which is what libctru duplicates at startup
    /// (0xFFFF0000 and 0xFFFF8000, the system handle namespace).
    fn duplicate_handle(&mut self, ctx: &mut Context, memory: &mut Memory) {
        let (out, handle) = (ctx.r[0], ctx.r[1]);
        let object =
            match handle {
                0xFFFF_0000 => Some(self.get(self.current_thread).cloned().unwrap_or(
                    Object::Thread {
                        priority: self.main_priority,
                        exited: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    },
                )),
                0xFFFF_8000 => Some(Object::Process),
                _ => self.get(handle).cloned(),
            };
        match object {
            Some(object) => {
                let copy = self.create(object);
                memory.write_u32(ctx.r[15], out, copy);
                ctx.r[0] = 0;
                ctx.r[1] = copy;
            }
            None => ctx.r[0] = INVALID_HANDLE,
        }
    }

    fn create_arbiter(&mut self, ctx: &mut Context, memory: &mut Memory) {
        let _ = memory;
        let handle = self.create(Object::Arbiter);
        ctx.r[0] = 0;
        ctx.r[1] = handle;
    }

    /// svcArbitrateAddress: the address arbiter, the primitive this ROM builds every lock,
    /// semaphore and one-shot gate out of. The kernel does not own the word's meaning — the
    /// guest compares it, sleeps, is signalled, and re-reads it.
    ///
    /// Types, per 3dbrew (Multi-threading#enum ArbitrationType): 0 SIGNAL, 1
    /// WAIT_IF_LESS_THAN, 2 DECREMENT_AND_WAIT_IF_LESS_THAN, 3 WAIT_IF_LESS_THAN_TIMEOUT,
    /// 4 DECREMENT_AND_WAIT_IF_LESS_THAN_TIMEOUT.
    fn arbitrate(&mut self, ctx: &mut Context, memory: &mut Memory) {
        // At the ROM's only arbitrate veneer (0x002CAB28, called from ten sites): r0 = arbiter
        // handle, r1 = address, r2 = type, r3 = value, r4:r5 = timeout in nanoseconds (loaded
        // from the caller's stack).
        let address = ctx.r[1];
        let kind = ctx.r[2];
        let value = ctx.r[3] as i32;
        *self.arbitrations.entry(kind).or_default() += 1;
        if std::env::var_os("MIRAI_ARB").is_some() {
            let current = memory.read_u32(ctx.r[15], address);
            if *self.arbitrations.get(&kind).unwrap_or(&0) < 8 {
                eprintln!(
                    "arb: tick={} handle={:#010X} address={:#010X} kind={kind} value={value} word={current:#010X} lr={:#010X} sp={:#010X} caller={:#010X}",
                    self.ticks, ctx.r[0], address, ctx.r[14], ctx.r[13],
                    memory.read_u32(ctx.r[15], ctx.r[13] + 0x1C),
                );
            }
        }
        ctx.r[0] = 0;
        // `MIRAI_ARB_ADDR=<address hex>[:<lines>]` reports every arbitrate call on one
        // address, whatever its type: `MIRAI_ARB` only keeps the first calls of each type, so
        // a lock the guest takes once a frame never shows up there.
        if let Some((want, limit)) = arb_watch() {
            if want == address {
                let seen = self.arb_watch_counts.entry(address).or_default();
                *seen += 1;
                if *seen <= limit {
                    let word = memory.read_u32(ctx.r[15], address);
                    eprintln!(
                        "arb@: n={} f{} tick={} kind={kind} value={value} word={word:#010X} waits={} lr={:#010X} caller={:#010X}",
                        *seen,
                        self.frames,
                        self.ticks,
                        self.waits.len(),
                        ctx.r[14],
                        memory.read_u32(ctx.r[15], ctx.r[13] + 0x1C),
                    );
                }
            }
        }
        match kind {
            // SIGNAL: resume up to `value` of the threads waiting on this address, highest
            // priority first; a negative value releases all of them
            0 => {
                let waiting = self
                    .waits
                    .values()
                    .filter(|wait| wait.address.is_some_and(|(word, _)| word == address))
                    .count() as u32;
                let wake = if value < 0 {
                    waiting
                } else {
                    waiting.min(value as u32)
                };
                if std::env::var_os("MIRAI_ARB_SIG").is_some() {
                    // a lock whose signal never arrives is a lost wakeup: every signal names
                    // its address so it can be paired with the park that waited for it
                    let seen = self.arb_sig_counts.entry(address).or_default();
                    *seen += 1;
                    if *seen <= 6 {
                        eprintln!(
                            "sig: f{} tick={} address={address:#010X} value={value} waiting={waiting} wake={wake} n={} lr={:#010X}",
                            self.frames,
                            self.ticks,
                            *seen,
                            ctx.r[14],
                        );
                    }
                }
                if wake > 0 {
                    *self.signals.entry(address).or_default() += wake;
                }
            }
            // the four wait forms: decrement first when the type asks for it, then sleep if
            // the word compares below the value
            1..=4 => {
                if kind == 2 || kind == 4 {
                    let current = memory.read_u32(ctx.r[15], address) as i32;
                    memory.write_u32(ctx.r[15], address, current.wrapping_sub(1) as u32);
                }
                let current = memory.read_u32(ctx.r[15], address) as i32;
                if current < value {
                    let until = if kind >= 3 {
                        let timeout = (ctx.r[5] as u64) << 32 | ctx.r[4] as u64;
                        deadline(self.ticks, timeout)
                    } else {
                        None
                    };
                    self.block(
                        ctx,
                        Wait {
                            handles: Vec::new(),
                            all: false,
                            until,
                            address: Some((address, value)),
                        },
                    );
                }
            }
            // an unknown type is a bug in the guest; leaving r0 = 0 is what a stub would do,
            // and the counter above makes it visible in the report
            _ => {}
        }
    }

    fn wait_synchronization1(&mut self, ctx: &mut Context) {
        // The ROM's veneer leaves the handle in r0 and the 64-bit timeout in r2:r3 (the
        // r0/r2/r3 order is the binary's, not 3dbrew's).
        let handle = ctx.r[0];
        if !self.has_handle(handle) {
            ctx.r[0] = INVALID_HANDLE;
            return;
        }
        let timeout = (ctx.r[3] as u64) << 32 | ctx.r[2] as u64;
        let wait = Wait {
            handles: vec![handle],
            all: true,
            until: deadline(self.ticks, timeout),
            address: None,
        };
        if std::env::var_os("MIRAI_WAIT1").is_some() {
            // a spin in a wait loop is either a handle nobody signals or one that is always
            // ready: the label says which object the guest asked about, and the verdict says
            // whether it was handed over at once
            self.waits_1 += 1;
            if self.waits_1 <= 40 {
                let ready = self.satisfied(&wait, self.ticks).is_some();
                eprintln!(
                    "wait1: #{n} handle={handle:#010X} ({label}) timeout={timeout:#X} ready={ready} thread={thread:#06X} lr={lr:#010X}",
                    n = self.waits_1,
                    label = self.label(handle),
                    thread = self.current_thread,
                    lr = ctx.r[14],
                );
            }
        }
        if let Some(ready) = self.satisfied(&wait, self.ticks) {
            let (result, _, events) = self.take(&wait, ready);
            self.clear_events(events);
            self.mutex_probe("take1", handle, ctx.r[14], ctx.r[15]);
            ctx.r[0] = result;
            ctx.r[1] = 0;
            return;
        }
        self.block(ctx, wait);
    }

    fn wait_synchronization_n(&mut self, ctx: &mut Context, memory: &mut Memory) {
        // svcWaitSynchronizationN's veneer (0x002C9D90): r0 = timeout low, r1 = handles,
        // r2 = count, r3 = wait_all, r4 = timeout high. The index comes back in r1 and the
        // veneer stores it through its own out pointer, so the kernel never writes it.
        let count = ctx.r[2].min(32);
        let all = ctx.r[3] != 0;
        let timeout = (ctx.r[4] as u64) << 32 | ctx.r[0] as u64;
        let mut handles = Vec::with_capacity(count as usize);
        for index in 0..count {
            let bytes = memory.peek(ctx.r[1].wrapping_add(index * 4), 4);
            handles.push(
                bytes
                    .iter()
                    .rev()
                    .fold(0u32, |value, byte| (value << 8) | *byte as u32),
            );
        }
        let wait = Wait {
            handles,
            all,
            until: deadline(self.ticks, timeout),
            address: None,
        };
        if wait.handles.iter().any(|&handle| !self.has_handle(handle)) {
            ctx.r[0] = INVALID_HANDLE;
            return;
        }
        if std::env::var_os("MIRAI_WAITN").is_some() {
            // a thread that polls with a zero timeout shows up here as one stream of calls
            self.waits_n += 1;
            if self.waits_n <= 24 || self.waits_n.is_multiple_of(50_000) {
                eprintln!(
                    "waitn: #{n} count={count} all={all} timeout={timeout:#X} handles={:?} pc={pc:#010X} thread={thread:#06X}",
                    wait.handles,
                    n = self.waits_n,
                    pc = ctx.r[15],
                    thread = self.current_thread,
                );
            }
        }
        if let Some(ready) = self.satisfied(&wait, self.ticks) {
            let (result, index, events) = self.take(&wait, ready);
            self.clear_events(events);
            ctx.r[0] = result;
            ctx.r[1] = index;
            return;
        }
        if wait
            .handles
            .iter()
            .any(|&handle| self.get(handle).is_none())
        {
            self.waits_on_nothing += 1;
        }
        self.block(ctx, wait);
    }

    // process

    fn get_process_info(&mut self, ctx: &mut Context, memory: &mut Memory) {
        let _ = memory;
        let kind = ctx.r[2];
        let value = match kind {
            0x0001 => 0x30,
            _ => 0,
        };
        // the veneer at 0x00132500 stores r1 through its own out pointer
        ctx.r[0] = 0;
        ctx.r[1] = value;
    }

    fn get_resource_limit(&mut self, ctx: &mut Context, memory: &mut Memory) {
        let _ = memory;
        let handle = self.create(Object::Process);
        ctx.r[0] = 0;
        ctx.r[1] = handle;
    }

    fn get_resource_limit_current_values(&mut self, ctx: &mut Context, memory: &mut Memory) {
        // svcGetResourceLimitCurrentValues(s64* values, Handle limit, ResourceLimitType* names, u32 count)
        let count = ctx.r[3].min(64);
        let values = ctx.r[0];
        for i in 0..count {
            memory.write_u32(ctx.r[15], values + i * 8, 0);
            memory.write_u32(ctx.r[15], values + i * 8 + 4, 0);
        }
        ctx.r[0] = 0;
    }

    // ipc

    fn connect_to_port(&mut self, ctx: &mut Context, memory: &mut Memory) {
        let name = read_string(memory, ctx.r[1], 12);
        let handle = match name.as_str() {
            "srv:" => self.create(Object::Port),
            // anything else still gets a session through srv:, but a direct connect is
            // how a title reaches a service it was given a port for
            _ => self.create(Object::Session(name)),
        };
        ctx.r[0] = 0;
        ctx.r[1] = handle;
    }

    fn send_sync_request(&mut self, ctx: &mut Context, memory: &mut Memory) {
        let handle = ctx.r[0];
        let buffer = command_buffer_address(ctx.tls, memory, ctx.r[15]);
        if self.handle_probe() {
            let label = self
                .get(handle)
                .map(object_label)
                .unwrap_or_else(|| "none".to_string());
            eprintln!(
                "handle: send {handle:#06X} {label} at frame {}",
                self.frames
            );
        }
        // a title that reports an error through err:f keeps the throwing call's return
        // chain on its stack, so the stack itself names the code that gave up
        if matches!(self.get(handle), Some(Object::Session(name)) if name == "err:f") {
            let command = CommandBuffer {
                base: buffer,
                pc: ctx.r[15],
            }
            .command(memory);
            eprintln!(
                "throw: err:f {command:#06X} at frame {} lr={:#010X} sp={:#010X}",
                self.frames, ctx.r[14], ctx.r[13]
            );
            for index in 0..40u32 {
                let at = ctx.r[13] + index * 4;
                let value = memory.read_u32(ctx.r[15], at);
                eprintln!("throw:   sp+{:#04X} = {value:#010X}", index * 4);
            }
        }
        match self.get(handle).cloned() {
            Some(Object::Port) => self.srv_request(buffer, memory, ctx),
            Some(Object::Session(name)) => {
                let started = self.profile.then(std::time::Instant::now);
                let command = CommandBuffer {
                    base: buffer,
                    pc: ctx.r[15],
                }
                .command(memory);
                if std::env::var_os("MIRAI_IPC_TRACE").is_some() {
                    eprintln!(
                        "ipc: {name} cmd={command:#010X} pc={:#010X} lr={:#010X} thread={:#06X}",
                        ctx.r[15], ctx.r[14], self.current_thread
                    );
                }
                if name == "dsp::DSP" && std::env::var_os("MIRAI_DSP_TRACE").is_some() {
                    eprintln!(
                        "dsp-trace cmd={command:#010X} pc={:#010X} lr={:#010X} sp={:#010X}",
                        ctx.r[15], ctx.r[14], ctx.r[13]
                    );
                    for index in 0..16u32 {
                        let at = ctx.r[13].wrapping_add(index * 4);
                        eprintln!(
                            "dsp-trace   sp+{:#04X} = {:#010X}",
                            index * 4,
                            memory.read_u32(ctx.r[15], at)
                        );
                    }
                }
                self.service_request(&name, buffer, memory, ctx);
                if let Some(started) = started {
                    *self
                        .profile_services
                        .entry((name.clone(), command))
                        .or_insert(std::time::Duration::ZERO) += started.elapsed();
                }
            }
            // a file session on the RomFS image speaks the same wire format a file:FILE
            // session uses, so it dispatches under that name
            Some(Object::RomFsImage) => {
                if std::env::var_os("MIRAI_IPC_TRACE").is_some() {
                    let command = CommandBuffer {
                        base: buffer,
                        pc: ctx.r[15],
                    }
                    .command(memory);
                    let caller = memory.read_u32(ctx.r[15], ctx.r[13].wrapping_add(12));
                    eprintln!(
                        "ipc: file:FILE(image) cmd={command:#010X} pc={:#010X} caller={caller:#010X} thread={:#06X}",
                        ctx.r[15], self.current_thread
                    );
                }
                self.service_request("file:FILE", buffer, memory, ctx)
            }
            Some(Object::File { .. }) => {
                if std::env::var_os("MIRAI_IPC_TRACE").is_some() {
                    let command = CommandBuffer {
                        base: buffer,
                        pc: ctx.r[15],
                    }
                    .command(memory);
                    let caller = memory.read_u32(ctx.r[15], ctx.r[13].wrapping_add(12));
                    eprintln!(
                        "ipc: file:FILE cmd={command:#010X} pc={:#010X} caller={caller:#010X} thread={:#06X}",
                        ctx.r[15], self.current_thread
                    );
                }
                self.service_request("file:FILE", buffer, memory, ctx)
            }
            _ => {
                // a request sent to a handle that is not a session is a guest that kept a
                // stale number; naming the sender and the command says which subsystem lost
                // track of its handle
                if self.handle_probe() {
                    let command = CommandBuffer {
                        base: buffer,
                        pc: ctx.r[15],
                    }
                    .command(memory);
                    eprintln!(
                        "badhandle: f{} handle={handle:#06X} cmd={command:#06X} lr={:#010X} sp={:#010X} r1={:#010X} r2={:#010X} r3={:#010X}",
                        self.frames, ctx.r[14], ctx.r[13], ctx.r[1], ctx.r[2], ctx.r[3]
                    );
                    for index in 0..10u32 {
                        let at = ctx.r[13] + index * 4;
                        eprintln!(
                            "badhandle:   sp+{:#04X} = {:#010X}",
                            index * 4,
                            memory.read_u32(ctx.r[15], at)
                        );
                    }
                }
                ctx.r[0] = 0x0D20_0001
            }
        }
    }

    fn srv_request(&mut self, base: u32, memory: &mut Memory, ctx: &mut Context) {
        let buffer = CommandBuffer {
            base,
            pc: ctx.r[15],
        };
        let command = buffer.command(memory);
        *self
            .commands
            .entry(("srv:".to_owned(), command))
            .or_default() += 1;
        match command {
            // RegisterClient
            0x0001 => buffer.reply(memory, 0x0001, &[]),
            // EnableNotification: hand back an event the caller waits on
            0x0002 => {
                let handle = self.create(Object::Event { signaled: false });
                buffer.reply_with_handle(memory, 0x0002, handle);
            }
            // GetServiceHandle(name[8], name_len, flags)
            0x0005 => {
                let mut bytes = [0u8; 8];
                bytes[0..4].copy_from_slice(&buffer.get(memory, 1).to_le_bytes());
                bytes[4..8].copy_from_slice(&buffer.get(memory, 2).to_le_bytes());
                let length = buffer.get(memory, 3).min(8) as usize;
                let name = String::from_utf8_lossy(&bytes[..length]).into_owned();
                if std::env::var_os("MIRAI_SRV").is_some() {
                    println!("srv: GetServiceHandle {name:?}");
                }
                let handle = self.create(Object::Session(name));
                buffer.reply_with_handle(memory, 0x0005, handle);
            }
            // Subscribe / Unsubscribe
            0x0009 | 0x000A => buffer.reply(memory, command, &[]),
            // ReceiveNotification: with nothing pending the caller blocks until a
            // notification arrives, which is the whole point of the notification thread;
            // answering `none''` instead would spin it forever
            0x000B => {
                self.blocked = Some((
                    self.current_thread,
                    Wait {
                        handles: Vec::new(),
                        all: false,
                        until: None,
                        address: None,
                    },
                ));
            }
            // IsServiceRegistered: every service this title asks for answers
            0x000E => buffer.reply(memory, 0x000E, &[1]),
            _ => {
                *self
                    .commands
                    .entry(("srv:".to_owned(), command))
                    .or_default() += 1;
                buffer.reply(memory, command, &[]);
            }
        }
        ctx.r[0] = 0;
    }

    fn service_request(&mut self, name: &str, base: u32, memory: &mut Memory, ctx: &mut Context) {
        let buffer = CommandBuffer {
            base,
            pc: ctx.r[15],
        };
        let command = buffer.command(memory);
        let seen = {
            let entry = self.commands.entry((name.to_owned(), command)).or_default();
            *entry += 1;
            *entry
        };
        if seen == 1 && std::env::var_os("MIRAI_IPC_NEW").is_some() {
            eprintln!(
                "new svc: {name} {command:#06X} at frame {} lr={:#010X} {}",
                self.frames,
                ctx.r[14],
                buffer.describe(memory)
            );
        }
        let only = std::env::var("MIRAI_IPC_ONLY").ok();
        let from = std::env::var("MIRAI_IPC_FROM")
            .ok()
            .and_then(|value| value.parse::<u64>().ok());
        let to = std::env::var("MIRAI_IPC_TO")
            .ok()
            .and_then(|value| value.parse::<u64>().ok());
        let in_window = from
            .is_some_and(|first| self.frames >= first && to.is_none_or(|last| self.frames <= last));
        if (std::env::var_os("MIRAI_IPC").is_some()
            && only.as_deref().is_none_or(|want| want == name))
            || in_window
        {
            eprintln!(
                "ipc: f{} {name} cmd={command:#06X} lr={:#010X} thread={:#06X} {}",
                self.frames,
                ctx.r[14],
                self.current_thread,
                buffer.describe(memory)
            );
            let mut raw = String::new();
            for i in 0..16 {
                raw.push_str(&format!("{:08X} ", buffer.get(memory, i)));
                if i == 0 {
                    let bytes = memory.peek(base, 0x40);
                    let text: String = bytes
                        .iter()
                        .map(|&byte| {
                            if (0x20..0x7F).contains(&byte) {
                                byte as char
                            } else {
                                '.'
                            }
                        })
                        .collect();
                    raw.push_str(&format!("| {text} "));
                }
            }
            eprintln!("ipc:   raw {raw}");
            for i in 9..16 {
                let value = buffer.get(memory, i);
                if (0x1_0000..0x1000_0000).contains(&value) {
                    let bytes = memory.peek(value & !3, 0x20);
                    let hex: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
                    let text: String = bytes
                        .iter()
                        .map(|&byte| {
                            if (0x20..0x7F).contains(&byte) {
                                byte as char
                            } else {
                                '.'
                            }
                        })
                        .collect();
                    eprintln!("ipc:     w{i}={value:#010X} [{hex}] {text}");
                }
            }
        }
        match (name, command) {
            // ptm:u: the shell, battery and pedometer answers (`ptm.cpp:42-70`). Each reply is
            // a single word, and the title asks for the pedometer state every few frames —
            // an empty reply leaves the caller reading whatever its buffer already held, which
            // is not a battery level or a shell state it can act on
            ("ptm:u", 0x0005) => buffer.reply(memory, 0x0005, &[0]),
            ("ptm:u", 0x0006) => buffer.reply(memory, 0x0006, &[1]),
            ("ptm:u", 0x0007) => buffer.reply(memory, 0x0007, &[5]),
            ("ptm:u", 0x0008) => buffer.reply(memory, 0x0008, &[0]),
            ("ptm:u", 0x0009) => buffer.reply(memory, 0x0009, &[0]),
            ("ptm:u", 0x000C) => buffer.reply(memory, 0x000C, &[0]),
            ("ptm:u", 0x000D) => buffer.reply(memory, 0x000D, &[]),
            ("ptm:u", 0x000E) => buffer.reply(memory, 0x000E, &[0]),
            ("fs:USER", 0x0802) => self.open_file(&buffer, memory, ctx),
            ("fs:USER", 0x0803) => self.open_file_directly(&buffer, memory, ctx),
            ("fs:USER", 0x0804) => self.delete_file(&buffer, memory, ctx),
            ("fs:USER", 0x0808) => self.create_file(&buffer, memory, ctx),
            ("fs:USER", 0x080B) => self.probe_open_directory(&buffer, memory, ctx),
            ("fs:USER", 0x080D) => self.control_archive(&buffer, memory, ctx),
            ("fs:USER", 0x080E) => self.close_archive(&buffer, memory, ctx),
            ("fs:USER", 0x0817) => self.is_sdmc_detected(&buffer, memory, ctx),
            ("fs:USER", 0x0818) => self.is_sdmc_writable(&buffer, memory),
            ("fs:USER", 0x0849) => self.archive_resource(&buffer, memory),
            ("fs:USER", 0x080C) => self.open_archive(&buffer, memory, ctx),
            ("file:FILE", 0x0802) => self.file_read(&buffer, memory, ctx),
            ("file:FILE", 0x0803) => self.file_write(&buffer, memory, ctx),
            ("file:FILE", 0x0804) => self.file_get_size(&buffer, memory, ctx),
            ("file:FILE", 0x0808) => self.file_close(&buffer, memory, ctx),
            // OpenLinkFile: a second handle onto the same file, so two readers keep
            // independent offsets. The title asks for one before it reads a voice stream,
            // and an answer without a handle left it using whatever the slot held
            ("file:FILE", 0x080C) => self.file_open_link(&buffer, memory, ctx),
            ("APT:A", 0x0001) => self.apt_get_lock_handle(&buffer, memory),
            ("APT:A", 0x0002) => self.apt_initialize(&buffer, memory),
            // IsRegistered: the title asks whether a library applet is loaded before it hands
            // it a parameter, and asks once a frame until the answer is yes
            ("APT:A", 0x0009) => self.apt_is_registered(&buffer, memory),
            // InquireNotification: what the applet last posted, and taking it clears it
            ("APT:A", 0x000B) => self.apt_inquire_notification(&buffer, memory),
            // SendParameter: the title hands the applet it is about to start its parameter
            ("APT:A", 0x000C) => self.apt_send_parameter(&buffer, memory),
            ("APT:A", 0x000D) => self.apt_parameter(&buffer, memory, ctx.tls, true),
            ("APT:A", 0x000E) => self.apt_parameter(&buffer, memory, ctx.tls, false),
            // CancelParameter: nothing is ever in flight, so there is nothing to take back
            ("APT:A", 0x000F) => buffer.reply(memory, 0x000F, &[0]),
            // ReplySleepQuery (0x003E0080): the applet's answer to the title's sleep query,
            // which the console answers with the result alone (`apt.cpp:1002-1012`)
            ("APT:A", 0x003E) => buffer.reply(memory, 0x003E, &[]),
            // PrepareToStartLibraryApplet: load the applet. The ones this host answers for
            // are built in, so loading it is just remembering that it is ready
            ("APT:A", 0x0018) => self.apt_prepare_library_applet(&buffer, memory),
            // StartLibraryApplet: run it. The software keyboard reads the parameter the title
            // just sent and answers with that parameter carrying the text the user typed
            ("APT:A", 0x001E) => self.apt_start_library_applet(&buffer, memory),
            // GetApplicationRunningMode: `NoApplication` (0) says the title is not running as an
            // application at all, which is not what a launched title is told. Registered on an
            // old 3DS is 1 (Azahar's applet_manager.h names the five values)
            ("APT:A", 0x0103) => buffer.reply(memory, 0x0103, &[1]),
            // cfg:u GetConfig: the config-savegame block the console keeps. Answering this
            // with "success" and no data leaves the caller's mapped buffer untouched, and the
            // caller cannot tell: it only sees the result word. See `config_block`.
            ("cfg:u", 0x0001) => self.cfg_get_config(&buffer, memory),
            // cfg:u GetRegion: 0 is Japan, the region this title was made for
            ("cfg:u", 0x0002) => buffer.reply(memory, 0x0002, &[0]),
            ("gsp::Gpu", 0x0001) => self.gsp_write_registers(&buffer, memory, 0x0001, false),
            ("gsp::Gpu", 0x0002) => self.gsp_write_registers(&buffer, memory, 0x0002, true),
            ("gsp::Gpu", 0x0003) => self.gsp_write_registers_repeat(&buffer, memory),
            ("gsp::Gpu", 0x0004) => self.gsp_read_registers(&buffer, memory),
            ("gsp::Gpu", 0x0005) => self.gsp_set_buffer_swap(&buffer, memory),
            ("gsp::Gpu", 0x0006) => self.gsp_set_command_list(&buffer, memory),
            ("gsp::Gpu", 0x0007) => self.gsp_request_dma(&buffer, memory),
            ("gsp::Gpu", 0x000C) => self.gsp_trigger_queue(&buffer, memory),
            ("gsp::Gpu", 0x000D) => self.gsp_display_transfer(&buffer, memory),
            ("gsp::Gpu", 0x000E) => self.gsp_texture_copy(&buffer, memory),
            ("gsp::Gpu", 0x000F) => self.gsp_memory_fill(&buffer, memory),
            ("gsp::Gpu", 0x0013) => self.gsp_register_interrupt(&buffer, memory),
            // ImportDisplayCaptureInfo: the scan-out the photo album captures and the save
            // writes out. An empty reply left the caller with no addresses at all.
            ("gsp::Gpu", 0x0018) => self.gsp_import_display_capture_info(&buffer, memory),
            // SaveVramSysArea: nothing of the GPU state has to be tucked away for the
            // system applet, so success is the whole answer.
            ("gsp::Gpu", 0x0019) => buffer.reply(memory, 0x0019, &[]),
            ("y2r:u", _) => self.y2r_request(&buffer, memory, ctx),
            ("cam:u", _) => self.camera_request(&buffer, memory),
            ("hid:USER", 0x000A) => self.hid_get_ipc_handles(&buffer, memory),
            ("dsp::DSP", 0x0001) => self.dsp_recv_data(&buffer, memory),
            ("dsp::DSP", 0x0002) => buffer.reply(memory, 0x0002, &[1]),
            ("dsp::DSP", 0x0003 | 0x0005 | 0x0007 | 0x0009 | 0x000A) => {
                buffer.reply(memory, command, &[])
            }
            ("dsp::DSP", 0x0004 | 0x000B) => buffer.reply(memory, command, &[1]),
            ("dsp::DSP", 0x0006) => buffer.reply(memory, 0x0006, &[0]),
            ("dsp::DSP", 0x0008) => buffer.reply(memory, 0x0008, &[self.dsp_semaphore]),
            ("dsp::DSP", 0x000C) => self.dsp_convert_address(&buffer, memory),
            ("dsp::DSP", 0x000D) => self.dsp_write_pipe(&buffer, memory),
            ("dsp::DSP", 0x000E | 0x0010) => self.dsp_read_pipe(&buffer, memory, command, ctx.tls),
            ("dsp::DSP", 0x000F) => buffer.reply(memory, 0x000F, &[0]),
            ("dsp::DSP", 0x0011) => self.dsp_load_component(&buffer, memory),
            ("dsp::DSP", 0x0012) => self.dsp_unload_component(&buffer, memory),
            ("dsp::DSP", 0x0013 | 0x0014) => buffer.reply(memory, command, &[]),
            ("dsp::DSP", 0x0015) => self.dsp_register_interrupts(&buffer, memory),
            ("dsp::DSP", 0x0016) => self.dsp_semaphore_event(&buffer, memory),
            ("dsp::DSP", 0x0017) => self.dsp_set_semaphore_mask(&buffer, memory),
            ("dsp::DSP", 0x001F) => buffer.reply(memory, 0x001F, &[0]),
            ("dsp::DSP", 0x0020) => buffer.reply(memory, command, &[]),
            ("dsp::DSP", 0x0021) => buffer.reply(memory, 0x0021, &[0]),
            _ => {
                // MIRAI_IPC_FALLBACK: a command nothing answered for. "Success but empty" is
                // the dangerous shape (see fs:USER 0x080B), so name every one of them.
                if std::env::var_os("MIRAI_IPC_FALLBACK").is_some() {
                    eprintln!(
                        "fallback: f{} {name} cmd={command:#06X} lr={:#010X}",
                        self.frames, ctx.r[14]
                    );
                }
                buffer.reply(memory, command, &[])
            }
        }
        ctx.r[0] = 0;
    }

    /// fs:USER OpenArchive (0x080C00C2): archive id, path type, path size, then the path
    /// behind a static buffer. The archive comes back as the 64-bit value every later call
    /// carries, low word first (the title's wrapper reads words 2 and 3).
    ///
    /// This is where the boot's play-coin read starts: archive 7 is shared extdata, and the
    /// title opens `/gamecoin.dat` inside it.
    fn open_archive(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        let id = buffer.get(memory, 1);
        let path_type = buffer.get(memory, 2);
        let path_size = buffer.get(memory, 3);
        let path_pointer = buffer.get(memory, 5);
        let path = memory.peek(path_pointer, (path_size as usize).min(0x100));
        let value = (id as u64) << 32 | self.next_archive;
        self.next_archive += 1;
        eprintln!(
            "fs:USER OpenArchive: id={id:#X} path type={path_type} size={path_size} {path:02X?}"
        );
        match Archive::open(self.archive_root.as_deref(), id, path_type, &path) {
            Ok(store) => {
                self.archives.insert(value, store);
                buffer.reply(memory, 0x080C, &[value as u32, (value >> 32) as u32]);
            }
            Err(error) => {
                eprintln!("archive: cannot open {id:#X}: {error}");
                buffer.fail(memory, 0x080C, FS_IO_ERROR);
            }
        }
        ctx.r[0] = 0;
    }

    /// fs:USER ControlArchive (0x080D0080): archive u64, action, input size, output size.
    /// Action 0 is commit; the archives here have nothing to flush, so success is the answer
    /// the title is waiting for.
    fn control_archive(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        let archive = buffer.get(memory, 1) as u64 | ((buffer.get(memory, 2) as u64) << 32);
        let action = buffer.get(memory, 3);
        eprintln!("fs:USER ControlArchive: {archive:#018X} action {action}");
        buffer.reply(memory, 0x080D, &[]);
        ctx.r[0] = 0;
    }

    /// fs:USER CloseArchive (0x080E0080): the archive u64. Dropping it matters: the title
    /// opens and closes the same archive several times, and a stale copy would hide a write
    fn close_archive(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        let archive = buffer.get(memory, 1) as u64 | ((buffer.get(memory, 2) as u64) << 32);
        self.archives.remove(&archive);
        buffer.reply(memory, 0x080E, &[]);
        ctx.r[0] = 0;
    }

    /// fs:USER IsSdmcDetected (0x0817): a u8 bool. Answering nothing left the title reading
    /// whatever the reply buffer held, and a title that decides it has no card stops writing
    /// its save at all — which is exactly what this one was doing.
    fn is_sdmc_detected(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        eprintln!("fs:USER IsSdmcDetected -> 1");
        buffer.reply(memory, 0x0817, &[1]);
        ctx.r[0] = 0;
    }
    /// fs:USER IsSdmcWritable (0x0818): a u8 bool. The photo save asks this before it writes
    /// and reports the card write-protected when it reads zero, so an empty reply stops the
    /// save with "SDカードが書き込み禁止になっています。" even though the card is detected.
    fn is_sdmc_writable(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        eprintln!("fs:USER IsSdmcWritable -> 1");
        buffer.reply(memory, 0x0818, &[1]);
    }
    /// fs:USER GetArchiveResource (0x0849): sector size, cluster size, total clusters and
    /// free clusters for the media the caller names. The photo save divides the free space
    /// by the size of one photo to say how many fit and refuses to save when there is none,
    /// so an empty reply leaves it reporting a full SD card. Mirror zakuro's figures: a
    /// 512-byte sector, 16 KiB clusters, 8 GiB total and 8 GiB free.
    fn archive_resource(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        buffer.reply(memory, 0x0849, &[0x200, 0x4000, 0x8_0000, 0x8_0000]);
    }
    /// fs:USER OpenFile (0x080201C2): transaction, archive u64, path type, path size, flags,
    /// attributes, then the path. OPEN_CREATE also permits a missing file.
    fn open_file(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        let archive = buffer.get(memory, 2) as u64 | ((buffer.get(memory, 3) as u64) << 32);
        let (path_type, path_size, path_pointer) = (
            buffer.get(memory, 4),
            buffer.get(memory, 5),
            buffer.get(memory, 9),
        );
        let path = decode_path(memory, path_type, path_size, path_pointer);
        let flags = buffer.get(memory, 6);
        eprintln!(
            "fs: at frame {} open_file {path} in {archive:#018X} lr={:#010X}",
            FRAME.load(std::sync::atomic::Ordering::Relaxed),
            ctx.r[14]
        );
        // Some titles open a stream by name through the archive session rather than
        // OpenFileDirectly; the host wants the same stream hand-off either way.
        if path.to_ascii_lowercase().ends_with(".bcstm") {
        } else if path.contains("/sound/") {
            eprintln!("sound: sound file {path} is not a .bcstm; not host-played");
        }
        if path.contains("m2r") {
            let words = memory.peek(ctx.r[13], 0x200);
            let mut line = String::from("fs: code in stack:");
            for chunk in words.chunks(4) {
                let word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                if (0x0010_0000..0x0036_0000).contains(&word) {
                    line.push_str(&format!(" {word:08X}"));
                }
            }
            eprintln!("{line}");
        }
        let Some(store) = self.archives.get_mut(&archive) else {
            buffer.fail(memory, 0x0802, FS_ARCHIVE_NOT_MOUNTED);
            ctx.r[0] = 0;
            return;
        };
        // The main save is opened with WRITE | CREATE and does not call CreateFile first.
        // Existing files are not truncated.
        if !store.files.contains_key(&path) {
            if flags & OPEN_CREATE == 0 {
                eprintln!("fs:USER OpenFile: {path} (flags {flags:#X}) in archive {archive:#018X} -> not found");
                buffer.fail(memory, 0x0802, FS_NOT_FOUND);
                ctx.r[0] = 0;
                return;
            }
            if let Err(error) = store.put(&path, Vec::new()) {
                eprintln!("archive: cannot create {path}: {error}");
                buffer.fail(memory, 0x0802, FS_IO_ERROR);
                ctx.r[0] = 0;
                return;
            }
        }
        eprintln!("fs:USER OpenFile: {path} (flags {flags:#X}) in archive {archive:#018X}");
        let handle = self.create(Object::File { archive, path });
        buffer.reply_with_handle(memory, 0x0802, handle);
        ctx.r[0] = 0;
    }

    /// fs:USER CreateFile (0x08080202): transaction, archive u64, path type, path size,
    /// attributes, file size u64, then the path. A console answers "already exists" and the
    /// title ignores that answer, so an existing file is left alone
    fn create_file(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        let archive = buffer.get(memory, 2) as u64 | ((buffer.get(memory, 3) as u64) << 32);
        let size = buffer.get(memory, 7) as u64 | ((buffer.get(memory, 8) as u64) << 32);
        let (path_type, path_size, path_pointer) = (
            buffer.get(memory, 4),
            buffer.get(memory, 5),
            buffer.get(memory, 10),
        );
        let path = decode_path(memory, path_type, path_size, path_pointer);
        let Some(store) = self.archives.get_mut(&archive) else {
            eprintln!("fs:USER CreateFile: {path} -> archive {archive:#018X} is not open");
            buffer.fail(memory, 0x0808, FS_ARCHIVE_NOT_MOUNTED);
            ctx.r[0] = 0;
            return;
        };
        let size = size.min(MAX_ARCHIVE_FILE_SIZE) as usize;
        eprintln!(
            "fs: at frame {} create_file {path} in {archive:#018X} lr={:#010X}",
            FRAME.load(std::sync::atomic::Ordering::Relaxed),
            ctx.r[14]
        );
        if let Some(file) = store.files.get(&path) {
            eprintln!(
                "fs:USER CreateFile: {path} exists ({} bytes, asked {size})",
                file.len()
            );
        } else if let Err(error) = store.put(&path, vec![0; size]) {
            eprintln!("archive: cannot create {path}: {error}");
            buffer.fail(memory, 0x0808, FS_IO_ERROR);
            ctx.r[0] = 0;
            return;
        } else {
            eprintln!(
                "fs:USER CreateFile: {path} created, {size} bytes, in archive {archive:#018X}"
            );
        }
        buffer.reply(memory, 0x0808, &[]);
        ctx.r[0] = 0;
    }

    /// fs:USER DeleteFile (0x08040142): transaction, archive u64, path type, path size, then
    /// the path
    fn delete_file(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        let archive = buffer.get(memory, 2) as u64 | ((buffer.get(memory, 3) as u64) << 32);
        let (path_type, path_size, path_pointer) = (
            buffer.get(memory, 4),
            buffer.get(memory, 5),
            buffer.get(memory, 7),
        );
        let path = decode_path(memory, path_type, path_size, path_pointer);
        let Some(store) = self.archives.get_mut(&archive) else {
            eprintln!("fs:USER DeleteFile: {path} -> archive {archive:#018X} is not open");
            buffer.fail(memory, 0x0804, FS_ARCHIVE_NOT_MOUNTED);
            ctx.r[0] = 0;
            return;
        };
        eprintln!("fs:USER DeleteFile: {path}");
        match store.delete(&path) {
            Ok(()) => buffer.reply(memory, 0x0804, &[]),
            Err(error) => {
                eprintln!("archive: cannot delete {path}: {error}");
                buffer.fail(memory, 0x0804, FS_IO_ERROR);
            }
        }
        ctx.r[0] = 0;
    }

    /// Whether the engine's start entry announced a playback on the music channel right
    /// now. A stream shows up as bytes that begin with `CSTM`, and anything that reads
    /// such a file — a list that looks up song lengths, a prefetch, a probe — would
    /// otherwise take the audio over, cutting off whatever is playing for a sound that
    /// never starts. Only the engine's start entry is the game deciding to play, and it
    /// reaches the host on the same frame as the read.
    /// The engine's channel index for one of its slot addresses, or `None` for an
    /// address that is not a channel slot.
    fn channel_of(slot: u32) -> Option<usize> {
        if (CHANNEL_SLOT_BASE..CHANNEL_SLOT_BASE + 64).contains(&slot) {
            Some(((slot - CHANNEL_SLOT_BASE) / 4) as usize)
        } else {
            None
        }
    }

    /// The sound id of the music channel's latest start entry, or zero when that entry
    /// is not current.
    /// Whether a CSTM read under the music channel's current start entry names that
    /// entry's sound. The first read under an id is taken as the mapping; later, a read
    /// of another file under the same start is a look at a different sound, not playback.
    /// Binds the stream to the voice the engine published on the music channel. The
    /// voice store and the start entry are the engine's own "play this stream through
    /// this voice"; no other channel can bind it. The sound-id mapping is not learned
    /// here: the stream still holds the previous file, and learning from it would pin
    /// the new id to the old file.
    /// Acts on a sighting when the engine's start entry for the stream slot lands on the
    /// same frame. Without that entry the read was a look at the file, not the game
    /// deciding to play it, and whatever owns the channel keeps it.
    /// Remember a stream the title opened. The player stays parked here until the
    /// title's stream player assigns its voice (`0x00807E98`); that assignment is the
    /// game's own "start this stream" and the clear that follows is its "stop".
    /// Reads the title's sound archive out of the RomFS on first use. The game reads the
    /// same 40 MB file itself at startup; the host needs its tables, not the runtime copy.
    fn sound_archive(&mut self) -> Option<&mut crate::audio::Archive> {
        if self.archive.is_none() && !self.archive_absent {
            let Some(romfs) = self.romfs.as_ref() else {
                self.archive_absent = true;
                return None;
            };
            let title = romfs.title.clone();
            let Some(tree) = title.romfs.as_ref() else {
                self.archive_absent = true;
                return None;
            };
            let path = "/sound/miku3ds.bcsar";
            let Ok(entry) = tree.lookup(path) else {
                eprintln!("sound: {path} is not in the RomFS");
                self.archive_absent = true;
                return None;
            };
            let began = std::time::Instant::now();
            let Some(bytes) = title.read_romfs(&entry, 0, entry.data_size as usize) else {
                eprintln!("sound: {path} could not be read");
                self.archive_absent = true;
                return None;
            };
            match crate::audio::Archive::parse(bytes) {
                Ok(archive) => {
                    eprintln!("sound: {path} parsed in {:?}", began.elapsed());
                    self.archive = Some(archive);
                }
                Err(error) => {
                    eprintln!("sound: {path}: {error}");
                    self.archive_absent = true;
                }
            }
        }
        self.archive.as_mut()
    }

    /// Read the sound archive before opening the audio device, avoiding a synchronous ~40 MB
    /// read on the first sound.
    pub fn prepare_audio(&mut self) {
        if self.host_waves && self.romfs.is_some() {
            self.sound_archive();
        }
    }

    /// Reads a title file by its RomFS path, for the sound files the archive names.
    fn read_title_file(&self, path: &str) -> Option<Vec<u8>> {
        let romfs = self.romfs.as_ref()?;
        let tree = romfs.title.romfs.as_ref()?;
        let entry = tree.lookup(path).ok()?;
        romfs.title.read_romfs(&entry, 0, entry.data_size as usize)
    }

    /// Decodes one resolved sound into a player. A wave sound comes out of the archive's
    /// wave archives; a stream file is a `.bcstm` the host decodes like the music channel's.
    fn decode_sound(
        &mut self,
        source: &Playable,
    ) -> Result<(crate::stream::Player, usize), String> {
        match source {
            Playable::Wave(wave) => {
                let decoded = {
                    let archive = self
                        .sound_archive()
                        .ok_or("the title has no sound archive")?;
                    archive.decode_wave(*wave)?
                };
                if std::env::var_os("MIRAI_SOUND_STATS").is_some() {
                    let peak = decoded
                        .samples
                        .iter()
                        .flat_map(|frame| frame.iter())
                        .map(|sample| sample.unsigned_abs())
                        .max()
                        .unwrap_or(0);
                    eprintln!(
                        "sound: wave {}/{}: {} frames, {} Hz, peak {peak}",
                        wave.archive,
                        wave.index,
                        decoded.samples.len(),
                        decoded.sample_rate
                    );
                }
                let loop_start = if decoded.loops {
                    decoded.loop_start as usize
                } else {
                    0
                };
                let player =
                    crate::stream::Player::from_frames(decoded.samples, decoded.sample_rate)
                        .with_loop(decoded.loops.then_some(decoded.loop_start as usize));
                Ok((player, loop_start))
            }
            Playable::Stream(path) => {
                // The archive names stream files relative to the sound directory; the
                // RomFS tree wants the full path.
                let path = if path.starts_with('/') {
                    path.clone()
                } else {
                    format!("/sound/{path}")
                };
                let bytes = self
                    .read_title_file(&path)
                    .ok_or_else(|| format!("{path} is not in the RomFS"))?;
                let player = crate::stream::Player::new(&bytes)?;
                // MIRAI_SOUND_STATS: the decoded stream's own numbers, to tell a file the
                // host decoded wrongly from one the game keeps silent on purpose.
                if std::env::var_os("MIRAI_SOUND_STATS").is_some() {
                    if let Ok(stream) = crate::stream::Bcstm::parse(&bytes) {
                        let frames = stream.decode(&bytes);
                        let peak = frames
                            .iter()
                            .flat_map(|frame| frame.iter())
                            .map(|sample| sample.unsigned_abs())
                            .max()
                            .unwrap_or(0);
                        let first = frames
                            .iter()
                            .position(|frame| frame[0] != 0 || frame[1] != 0)
                            .unwrap_or(usize::MAX);
                        eprintln!(
                            "sound: {path}: {} frames, {} Hz, {} ch, peak {peak}, first sample {first}",
                            frames.len(),
                            stream.sample_rate,
                            stream.channels
                        );
                    }
                }
                Ok((player, 0))
            }
        }
    }

    /// The engine's start entry named `sound` on `channel`. The sound is resolved to its
    /// file and decoded here; the player waits until the engine publishes the voice that
    /// plays it, which is the game's "now play". The music channel keeps its own stream
    /// path (seeks and play-head anchoring), so its streams are left to it.
    fn note_start_sound(&mut self, channel: usize, sound: u32, start_ms: u32) {
        if let Some(previous) = self.channel_sounds[channel].take() {
            if previous.started {
                // The engine replaces the channel's sound: the old file stops on this frame.
                self.audio.channels[previous.host].player = None;
                self.audio.channels[previous.host].paused = false;
            }
        }
        // A stream on this channel is replaced as well: the engine's start entry is the
        // decision to play something else there.
        self.stop_channel_stream(channel);
        if !self.host_waves {
            return;
        }
        let log = std::env::var_os("MIRAI_SOUND_LOG").is_some();
        let (name, source, volume) = {
            let Some(archive) = self.sound_archive() else {
                return;
            };
            let name = archive.name(sound).unwrap_or_default();
            match archive.sound(sound) {
                Some(crate::audio::Sound::Waves { wave, volume }) => (
                    name.clone(),
                    Some((
                        Playable::Wave(wave),
                        format!("{name} wave {}/{}", wave.archive, wave.index),
                    )),
                    volume,
                ),
                Some(crate::audio::Sound::Stream { path, volume }) => (
                    name.clone(),
                    Some((Playable::Stream(path.clone()), format!("{name} {path}"))),
                    volume,
                ),
                None => (name, None, 1.0),
            }
        };
        // The engine's own setter names the level; the archive's volume is only the
        // fallback for a sound the engine starts without setting one.
        let volume = self.slot_volume[channel].unwrap_or(volume);
        let Some((source, description)) = source else {
            if log {
                eprintln!(
                    "wave: f{} ch{} id={sound:#010X} {name} is not in the archive",
                    self.frames, channel
                );
            }
            return;
        };
        let wave = match source {
            // The engine named a stream: the host plays it itself, from the position the
            // StartParam gives, and starting when the engine publishes the voice.
            Playable::Stream(path) => {
                // The engine has not played anything yet: its sound update processes the
                // queued start, and the host starts the stream in that same update.
                if log {
                    eprintln!(
                        "wave: f{} ch{} queued id={sound:#010X} {path} at {start_ms} ms",
                        self.frames, channel
                    );
                }
                self.pending_streams.push((channel, sound, start_ms));
                return;
            }
            Playable::Wave(wave) => wave,
        };
        let (player, loop_start) = match self.decode_sound(&Playable::Wave(wave)) {
            Ok(decoded) => decoded,
            Err(error) => {
                eprintln!(
                    "wave: f{} ch{} id={sound:#010X} {description}: {error}",
                    self.frames, channel
                );
                return;
            }
        };
        if log {
            eprintln!(
                "wave: f{} ch{} start id={sound:#010X} {description} ({} frames)",
                self.frames,
                channel,
                player.len()
            );
        }
        self.channel_sounds[channel] = Some(ChannelSound {
            sound,
            player: Some(player),
            host: channel,
            gain: volume,
            started: false,
            dsp_voices: Vec::new(),
            loop_start,
            engine_looped: false,
        });
    }

    /// The engine's voice volume setter (0x0026CBE0) reported the level it computed for a
    /// player-level voice object: the object the channel's slot publishes, or is about to.
    fn set_engine_volume(&mut self, voice: u32, volume: f32) {
        let volume = volume.max(0.0);
        if voice == 0 || !volume.is_finite() {
            return;
        }
        if let Some(channel) = (0..16).find(|&channel| self.slot_voice[channel] == voice) {
            self.slot_volume[channel] = Some(volume);
            if std::env::var_os("MIRAI_VOLUME_LOG").is_some() {
                eprintln!(
                    "volume: f{} ch{} = {volume:.4} (voice {voice:#010X})",
                    self.frames, channel
                );
            }
            self.apply_channel_volume(channel, volume);
            return;
        }
        self.pending_volume.insert(voice, volume);
        if std::env::var_os("MIRAI_VOLUME_LOG").is_some() {
            eprintln!(
                "volume: f{} voice={voice:#010X} {volume:.4} held until its slot names it",
                self.frames
            );
        }
        if self.pending_volume.len() > 64 {
            self.pending_volume.clear();
        }
    }

    /// Applies a level the engine's setter just gave to one channel's voice.
    fn apply_channel_volume(&mut self, channel: usize, volume: f32) {
        let log = std::env::var_os("MIRAI_SOUND_LOG").is_some();
        let mut host = None;
        if let Some(sound) = self.channel_sounds[channel].as_mut() {
            sound.gain = volume;
            if sound.started {
                host = Some(sound.host);
            }
        }
        if let Some(stream) = self.channel_streams[channel].as_mut() {
            stream.gain = volume;
            if stream.started {
                host = Some(stream.host);
            }
        }
        if let Some(host) = host {
            let out = &mut self.audio.channels[host];
            out.gain = volume;
            out.ramp_to = volume;
            out.ramp_step = 0.0;
            if log {
                eprintln!("volume: f{} ch{} = {volume:.3}", self.frames, channel);
            }
        }
    }

    /// The engine published a voice on `channel`: the sound its start entry named begins
    /// here, so the host starts playing the file it decoded.
    fn start_channel_sound(&mut self, channel: usize) {
        let Some((host, sound, started, length, gain)) =
            self.channel_sounds[channel].as_ref().map(|play| {
                (
                    play.host,
                    play.sound,
                    play.started,
                    play.player.as_ref().map_or(0, crate::stream::Player::len),
                    play.gain,
                )
            })
        else {
            return;
        };
        if started {
            return;
        }
        let player = self.channel_sounds[channel]
            .as_mut()
            .and_then(|play| play.player.take());
        let Some(player) = player else {
            self.channel_sounds[channel] = None;
            return;
        };
        self.audio.set_stream(host, player);
        self.audio.channels[host].preroll = false;
        self.audio.channels[host].paused = false;
        self.audio.channels[host].gain = gain;
        self.audio.channels[host].ramp_to = gain;
        self.audio.channels[host].ramp_step = 0.0;
        if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
            eprintln!(
                "wave: f{} ch{} playing id={sound:#010X} {length} frames gain {gain:.3}",
                self.frames, channel
            );
        }
        if let Some(play) = self.channel_sounds[channel].as_mut() {
            play.started = true;
        }
    }

    /// The engine released the channel's voice: the sound playing there stops now.
    fn stop_channel_sound(&mut self, channel: usize) {
        let Some(play) = self.channel_sounds[channel].take() else {
            return;
        };
        // The engine releases the channel's previous voice before it starts the next sound;
        // that release names the old playback, and the just-parked one has no voice yet.
        if !play.started {
            return;
        }
        self.audio.channels[play.host].player = None;
        self.audio.channels[play.host].paused = false;
        if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
            eprintln!(
                "wave: f{} ch{} stopped id={:#010X}",
                self.frames, channel, play.sound
            );
        }
    }

    /// Starts the streams whose start entries the title queued, at the moment the engine's
    /// own sound update processes them.
    fn flush_pending_streams(&mut self) {
        if self.pending_streams.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_streams);
        let log = std::env::var_os("MIRAI_SOUND_LOG").is_some();
        for (channel, sound, start_ms) in pending {
            let Some(archive) = self.sound_archive() else {
                return;
            };
            let Some(crate::audio::Sound::Stream { path, volume }) = archive.sound(sound) else {
                continue;
            };
            let gain = self.slot_volume[channel].unwrap_or(volume);
            if std::env::var_os("MIRAI_VOLUME_LOG").is_some() {
                eprintln!(
                    "volume: f{} ch{} stream {path} gain {gain:.4} ({})",
                    self.frames,
                    channel,
                    if self.slot_volume[channel].is_some() {
                        "engine setter"
                    } else {
                        "archive"
                    }
                );
            }
            self.start_channel_stream_file(channel, &path, gain, log, start_ms);
        }
    }

    /// Read compressed data synchronously, prepare the first block from the position StartParam
    /// names, and wait for the driver to enable playback.
    fn start_channel_stream_file(
        &mut self,
        channel: usize,
        path: &str,
        gain: f32,
        log: bool,
        start_ms: u32,
    ) {
        let full = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/sound/{path}")
        };
        let (absolute_data, absolute_end) = {
            let Some(romfs) = self.romfs.as_ref() else {
                return;
            };
            let Some(tree) = romfs.title.romfs.as_ref() else {
                return;
            };
            let Ok(entry) = tree.lookup(&full) else {
                eprintln!(
                    "wave: f{} ch{} {full} is not in the RomFS",
                    self.frames, channel
                );
                return;
            };
            (
                tree.data_start() + entry.data_offset(),
                tree.data_start() + entry.data_offset() + entry.data_size,
            )
        };
        let began = std::time::Instant::now();
        let Some(bytes) = self.read_title_file(&full) else {
            eprintln!(
                "wave: f{} ch{} {full} could not be read",
                self.frames, channel
            );
            return;
        };
        let stream = match crate::stream::Bcstm::parse(&bytes) {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("wave: f{} ch{} {full}: {error}", self.frames, channel);
                return;
            }
        };
        let (data_offset, block_size, block_samples, channels, rate, seconds) = (
            stream.data_offset,
            stream.block_size,
            stream.block_samples,
            stream.channels,
            stream.sample_rate,
            stream.duration_seconds(),
        );
        // The engine gives the position in milliseconds and starts the stream at the block
        // that holds it: the same conversion it applies to every stream.
        let engine_start = {
            let samples = (start_ms as f64 * rate as f64 / 1000.0) as usize;
            samples / block_samples.max(1) * block_samples
        };
        // The engine's own stream player decodes block by block; the host does the same,
        // so the file is installed on this frame and the engine's enable frame starts it.
        let player = match crate::stream::Player::stream(stream, bytes, engine_start) {
            Ok(player) => player,
            Err(error) => {
                eprintln!("wave: f{} ch{} {full}: {error}", self.frames, channel);
                return;
            }
        };
        if log {
            eprintln!(
                "wave: f{} ch{} start {full} ({} ch, {} Hz, {:.1}s) from sample {} ready in {:?} at tick {}",
                self.frames,
                channel,
                channels,
                rate,
                seconds,
                engine_start,
                began.elapsed(),
                self.audio.ticks()
            );
        }
        // The new sound owns the channel from here; an enable requested for the sound it
        // replaced must not start this one.
        self.stream_enable_requested[channel] = false;
        self.channel_streams[channel] = Some(ChannelStream {
            path: full,
            host: channel,
            gain,
            absolute_data,
            absolute_end,
            data_offset,
            block_size,
            block_samples,
            channels,
            engine_start,
            player: Some(player),
            started: false,
            dsp_voices: Vec::new(),
        });
        // The engine may have enabled the voice before the entry reached the host; starting
        // here is still the engine's own frame.
        if std::mem::take(&mut self.stream_enable_requested[channel]) {
            self.start_channel_stream(channel, "start-entry");
        }
    }

    /// The engine's own start signal. Its player turns a stream's two DSP voices on when
    /// the sound actually begins; a single voice turning on is a one-shot sound. When a
    /// pair shows up while a channel's stream is decoded and waiting, that stream starts
    /// now, on the frame the engine chose, so the host and the title share one clock.
    /// The engine published a voice for this channel's stream: the game has started playing
    /// it. The title's reads have already named the start sample, so the parked player is
    /// moved there before it is handed to the mixer.
    fn start_channel_stream(&mut self, channel: usize, reason: &str) {
        let Some(started) = self.channel_streams[channel]
            .as_ref()
            .map(|stream| stream.started)
        else {
            return;
        };
        if started {
            return;
        }
        // The engine named the position before the decode began. Add the frames this decode
        // took, so the host joins the engine's voice where it is now, not a second behind.
        let Some((host, skip, path, length, player)) =
            self.channel_streams[channel].as_mut().map(|stream| {
                let skip = stream.engine_start;
                let path = stream.path.clone();
                let length = stream.player.as_ref().map_or(0, crate::stream::Player::len);
                (stream.host, skip, path, length, stream.player.take())
            })
        else {
            return;
        };
        let Some(player) = player else { return };
        // The driver writes the fading-in level during this same frame, after it enables
        // the voice, so the stream starts silent and the driver's config is followed just
        // before mixing. Starting at the setter level gave the first frames full volume.
        self.audio.set_stream(host, player);
        self.audio.channels[host].preroll = false;
        self.audio.channels[host].paused = false;
        self.audio.channels[host].gain = 0.0;
        self.audio.channels[host].ramp_to = 0.0;
        self.audio.channels[host].ramp_step = 0.0;
        if let Some(stream) = self.channel_streams[channel].as_mut() {
            stream.started = true;
        }
        self.stream_gain_live[channel] = true;
        if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
            eprintln!(
                "wave: f{} ch{} playing {path} from sample {skip} ({length} frames) ({reason}) at tick {}",
                self.frames, channel, self.audio.ticks()
            );
        }
    }

    /// The engine released this channel's voice or replaced its sound: the hosted stream
    /// stops on the same frame.
    fn stop_channel_stream(&mut self, channel: usize) {
        self.stream_enable_requested[channel] = false;
        self.stream_gain_live[channel] = false;
        let Some(stream) = self.channel_streams[channel].take() else {
            return;
        };
        if !stream.started {
            return;
        }
        self.audio.channels[stream.host].player = None;
        self.audio.channels[stream.host].paused = false;
        if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
            eprintln!(
                "wave: f{} ch{} stopped {}",
                self.frames, channel, stream.path
            );
        }
    }

    /// Installs a channel stream's background decode once it lands. A voice published while
    /// the file was still decoding starts here, one frame at worst after its start.
    /// Follows a channel stream when the title reads from a new place while it is playing:
    /// a dragged progress bar, a chart offset. The read jump is the seek.
    /// Records an image read that covers a channel stream's bytes. The title's own player
    /// reads the file the same way it reads the music channel's stream, and its jumps are
    /// the seek targets.
    /// The named-file counterpart of `note_channel_stream_image_read`: the read offset is
    /// already relative to the file the title opened.
    /// Follows the title when it seeks a stream it is already playing. The play entry
    /// writes the start sample and the reader jumps; the read jump is the seek, and the
    /// host must move to the same sample instead of playing on from the old position.
    /// Installs a background decode once its worker finishes, then starts it if the
    /// title has already assigned the stream's voice.
    /// The title keeps the stream's voice in `manager+0x530` (`0x00807E98`, manager
    /// `0x00807968`). A non-zero value is the game starting that stream; zero is the
    /// release that precedes a stop or a switch.
    /// MIRAI_VOICE_POS: the DSP's own play head for every channel that has a buffer,
    /// every thirty frames. This is the position the title's audio is actually at,
    /// rather than an offset guessed from the bytes the title has read ahead.
    /// MIRAI_PLAY_HEAD: follows the DSP's own play head through the title's stream.
    /// A stream is a pair of voices (channels 0 and 1) playing one 14336-sample buffer
    /// at a time; the position inside the buffer plus the buffers already finished is
    /// the sample the title is actually at. This is the title's clock, not an estimate
    /// from how far ahead it has read.
    /// Remembers the first bytes of a block the title read, so the DSP voice the engine
    /// copies it into can be named. A few are kept: the voice may be programmed a frame or
    /// The engine's audio driver hands a voice to the DSP, or takes it back. These are the
    /// engine's own acts: the start entry only registers a sound, and the driver enables the
    /// voice later, when the sound becomes audible. The host follows them instead of looking
    /// for edges in the DSP state.
    fn driver_voice_enabled(&mut self, voice: usize, memory: &mut Memory) {
        let Some(channel) = self
            .driver_channel
            .get(voice)
            .copied()
            .flatten()
            .map(usize::from)
        else {
            return;
        };
        if std::env::var_os("MIRAI_DRIVER_LOG").is_some() {
            let config = self.audio.layout.voices.configurations + voice as u32 * 192;
            eprintln!(
                "dsp config: f{} voice={voice} ch={channel} dirty={:#X} enable={} position={} buffer={:#X} length={} block={:#X}",
                self.frames,
                memory.read32(config),
                memory.read8(config + 0xA0),
                memory.read32(config + 0xA4),
                memory.read32(config + 0xAC),
                memory.read32(config + 0xB0),
                memory.read32(config + 0xBE)
            );
        }
        // MIRAI_BUFFER_PROBE: what the engine actually wrote into the DSP voice's buffer.
        // It settles whether a difference against the DSP's own output is the host's or the
        // DSP model's: the buffer's first bytes are the file's bytes at the read position.
        if std::env::var_os("MIRAI_BUFFER_PROBE").is_some() {
            let config = self.audio.layout.voices.configurations + voice as u32 * 192;
            let address = memory.read32(config + 0xAC) & !3;
            let length = memory.read32(config + 0xB0);
            let mut heads = String::new();
            for (name, base) in [
                ("raw", address),
                ("f1f", address & 0x1FFF_FFFF),
                ("f0f", address & 0x0FFF_FFFF),
            ] {
                heads.push_str(&format!("{name}[{base:#010X}]="));
                for index in 0..4 {
                    heads.push_str(&format!(
                        "{:08X} ",
                        memory.read32(base.wrapping_add(index * 4))
                    ));
                }
            }
            let start = self.channel_streams[channel]
                .as_ref()
                .map_or(0, |stream| stream.engine_start);
            eprintln!(
                "buffer probe: f{} voice={voice} ch={channel} address={address:#010X} length={length} engine_start={start} {heads}",
                self.frames
            );
        }
        let log = std::env::var_os("MIRAI_SOUND_LOG").is_some();
        if self.channel_streams[channel].is_some() {
            let (started, ready, host, mine) = {
                let stream = self.channel_streams[channel]
                    .as_mut()
                    .expect("checked above");
                if log {
                    eprintln!(
                        "wave: f{} ch{} stream voice enabled by the engine (DSP voice {voice})",
                        self.frames, channel
                    );
                }
                let mine = stream.dsp_voices.contains(&voice);
                if !mine {
                    stream.dsp_voices.push(voice);
                }
                (stream.started, stream.player.is_some(), stream.host, mine)
            };
            if started {
                // An enable for a playing stream: the pair's other voice joins, or the
                // engine resumes it. Neither starts a new sound.
                if mine {
                    self.audio.channels[host].paused = false;
                    if log {
                        eprintln!(
                            "wave: f{} ch{} resumed by the engine (DSP voice {voice})",
                            self.frames, channel
                        );
                    }
                }
                return;
            }
            if ready {
                self.start_channel_stream(channel, "driver-enable");
            } else {
                self.stream_enable_requested[channel] = true;
            }
            return;
        }
        if let Some(play) = self.channel_sounds[channel].as_mut() {
            if !play.dsp_voices.contains(&voice) {
                play.dsp_voices.push(voice);
            }
            if !play.started {
                self.start_channel_sound(channel);
            }
        }
    }

    /// The engine's driver disabled a voice: a pause (the sound stays queued) or the first
    /// half of a stop. A hosted stream pauses here; a released stream is stopped by the
    /// release entry, which arrives on the same or a later frame.
    fn driver_voice_disabled(&mut self, voice: usize) {
        let Some(channel) = self
            .driver_channel
            .get(voice)
            .copied()
            .flatten()
            .map(usize::from)
        else {
            return;
        };
        if let Some(stream) = self.channel_streams[channel].as_ref() {
            // Only the voices this playback was enabled on can pause it: the engine
            // disables the old pair's voices while it switches streams.
            if stream.started && stream.dsp_voices.contains(&voice) {
                self.audio.channels[stream.host].paused = true;
                if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
                    eprintln!(
                        "wave: f{} ch{} paused by the engine (DSP voice {voice})",
                        self.frames, channel
                    );
                }
            }
        }
    }

    /// Binds the stream just installed to the start the engine announced for it. The
    /// voice store can arrive before the read that installs the file, so the binding is
    /// completed here from the music channel's own slot.
    pub fn on_voice_store(&mut self, address: u32, value: u32, memory: &mut Memory) {
        if let Some(index) = Self::channel_of(address) {
            self.slot_voice[index] = value;
            // The engine sets the level before it publishes the voice, so the value was
            // held until the slot named the object it belongs to.
            if let Some(volume) = self.pending_volume.remove(&value) {
                self.slot_volume[index] = Some(volume);
                if std::env::var_os("MIRAI_VOLUME_LOG").is_some() {
                    eprintln!(
                        "volume: f{} ch{} = {volume:.4} (voice {value:#010X} published)",
                        self.frames, index
                    );
                }
                self.apply_channel_volume(index, volume);
            }
            // The engine publishes the voice it just started on this channel: that store is
            // the sound's start, and the wave parked by the start entry begins here.
            if value != 0 && self.channel_sounds[index].is_some() {
                self.start_channel_sound(index);
            }
            // A stream does not start on this store: the slot publication only registers
            // the voice. The engine's driver starts it later, on the enable entry, and
            // that is the frame the music is actually audible.
        }
        // MIRAI_VOICE_DUMP: show the engine's own objects behind a voice store, so the
        // host can learn where a sound's samples live instead of guessing.
        if std::env::var_os("MIRAI_VOICE_DUMP").is_some() && value != 0 {
            let dump = |memory: &mut Memory, at: u32, count: usize| -> String {
                let mut words = Vec::with_capacity(count);
                for index in 0..count {
                    words.push(memory.read_u32(0, at.wrapping_add(index as u32 * 4)));
                }
                format!("{words:08X?}")
            };
            eprintln!(
                "voice object: f{} slot={address:#010X} voice={value:#010X} {}",
                self.frames,
                dump(memory, value, 48)
            );
            for (name, offset) in [("bound", 0x0C), ("field10", 0x10), ("field14", 0x14)] {
                let pointer = memory.read_u32(0, value.wrapping_add(offset));
                if (0x0800_0000..0x0880_0000).contains(&pointer) {
                    eprintln!(
                        "voice {name}: f{} at={pointer:#010X} {}",
                        self.frames,
                        dump(memory, pointer, 24)
                    );
                    // Follow the voice group's first two pointers: if the engine keeps the
                    // DSP channel index anywhere for this voice, it lives in these.
                    for index in 1..3usize {
                        let child = memory.read_u32(0, pointer.wrapping_add(index as u32 * 4));
                        if (0x0800_0000..0x0880_0000).contains(&child) {
                            eprintln!(
                                "voice {name}[{index}]: f{} at={child:#010X} {}",
                                self.frames,
                                dump(memory, child, 24)
                            );
                        }
                    }
                }
            }
        }
        if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
            eprintln!("slot: f{} at={address:#010X} v={value:#010X}", self.frames);
        }
    }

    pub fn on_hook(
        &mut self,
        ctx: &Context,
        address: u32,
        start_voice: u32,
        volume: f32,
        memory: &mut Memory,
    ) {
        if std::env::var_os("MIRAI_SOUND_HOOKS").is_some_and(|value| value == "0") {
            return;
        }
        crate::kernel::count_hook(address);
        // MIRAI_DRIVER_LOG: the audio driver's own voice programming. The title's start entry
        // only registers a sound; the driver hands the voice to the DSP later (enable 0x00180978,
        // disable 0x0017CAC0, configuration 0x001811A4). These are the engine's own acts, so
        // they say when a stream really begins to be audible.
        if matches!(address, 0x00180978 | 0x0017CAC0 | 0x001811A4) {
            if address == 0x001811A4 {
                // The driver configures a voice from a buffer that lives inside one of the
                // engine's voice objects; that slot names the engine channel this DSP voice
                // belongs to. This is the engine's own link between channel and DSP voice.
                let index = (ctx.r[1] as usize) % 24;
                let pointer = ctx.r[2];
                // The driver's buffer pointer lives inside the voice object the channel's slot
                // names. A pointer that belongs to no published object (one-shot effects the
                // engine keeps in its own pool) clears the entry: DSP voice indices are reused,
                // and an old mapping must not outlive the object it named.
                let mut found = None;
                for channel in 0..16 {
                    let voice = memory.read_u32(0, 0x0080_7E94 + 4 * channel);
                    if voice != 0 && pointer >= voice && pointer - voice < 0x2000 {
                        found = Some(channel as u8);
                        break;
                    }
                }
                self.driver_channel[index] = found;
            } else {
                // The engine's link between a DSP voice and one of its channels is the voice
                // object's address: the driver hands over a buffer that lives inside it. Look
                // it up on every event, because the DSP reuses voice indices for other channels.
                // The mapping was refreshed by the configuration event the driver sends for
                // this same voice right before enabling it.
                let voice = (ctx.r[1] as usize) % 24;
                if address == 0x00180978 {
                    self.driver_voice_enabled(voice, memory);
                } else {
                    self.driver_voice_disabled(voice);
                }
            }
        }
        if std::env::var_os("MIRAI_DRIVER_LOG").is_some()
            && matches!(address, 0x00180978 | 0x0017CAC0 | 0x001811A4)
        {
            let slots: Vec<u32> = (0..4)
                .map(|channel| memory.read_u32(0, 0x0080_7E94 + 4 * channel))
                .collect();
            eprintln!(
            "drv: f{} entry={address:#010X} r0={:#010X} r1={:#010X} r2={:#010X} r3={:#010X} lr={:#010X} slots={slots:08X?}",
            self.frames, ctx.r[0], ctx.r[1], ctx.r[2], ctx.r[3], ctx.r[14]
        );
        }
        // MIRAI_CMD_LOG: the sound thread's per-channel command execution. The engine drains a
        // queue for each of the fifteen channels here; this is the frame the engine acts on a
        // command (start/pause/stop/seek), not the frame the title queued it.
        if std::env::var_os("MIRAI_CMD_LOG").is_some() {
            match address {
                0x0010F2C4 => {
                    if self.frames.is_multiple_of(60) {
                        eprintln!("cmd: f{} sound update", self.frames);
                    }
                }
                0x0015763C | 0x001576E0 => {
                    let manager = ctx.r[0].wrapping_sub(4);
                    let channel = ctx.r[1]
                        .wrapping_sub(0x52C)
                        .wrapping_sub(manager)
                        .wrapping_div(4);
                    eprintln!(
                    "cmd: f{} exec={address:#010X} channel={} first={:#010X} second={:#010X} lr={:#010X}",
                    self.frames, channel, ctx.r[2], ctx.r[3], ctx.r[14]
                );
                }
                0x002E5840 | 0x002E58B4 | 0x002E5C38 | 0x002E5D4C => {
                    let object = ctx.r[0];
                    let vtable = memory.read_u32(0, object);
                    eprintln!(
                    "cmd: f{} dispatch={address:#010X} object={object:#010X} vtable={vtable:#010X} r1={:#010X} r2={:#010X} r3={:#010X} lr={:#010X}",
                    self.frames, ctx.r[1], ctx.r[2], ctx.r[3], ctx.r[14]
                );
                }
                _ => {}
            }
        }
        match address {
            // The engine's start entry names the slot it is about to play through; a stream
            // read in the same frame binds to it.
            0x0033F34C => {
                let channel = Self::channel_of(ctx.r[1]);
                // The start entry's last argument is a StartParam struct. Flag bit 0 marks a
                // start position, which sits in word[+8] in milliseconds.
                let start_param = memory.read_u32(0, ctx.r[13].wrapping_add(8));
                let start_ms = if start_param != 0 && memory.read_u32(0, start_param) & 1 != 0 {
                    memory.read_u32(0, start_param.wrapping_add(8))
                } else {
                    0
                };
                if let Some(channel) = channel {
                    // The engine names the channel, the slot, the sound and the position; the
                    // host mirrors all fifteen channels from these facts alone.
                    self.channel_start[channel] = (self.frames, ctx.r[2]);
                    self.channel_start_ms[channel] = start_ms;
                    // The engine sets the new voice's level during this very call; until then
                    // the previous sound's level must not leak into it.
                    self.slot_volume[channel] = None;
                    self.note_start_sound(channel, ctx.r[2], start_ms);
                }
                // MIRAI_VOICE_DUMP: how the engine resolves a sound id. The manager keeps a
                // resolver object at +0x08; its vtable method at +0x0C fills the descriptor
                // the start entry then programs into a voice. Printing the object and the
                // method address names the code to read next.
                if std::env::var_os("MIRAI_VOICE_DUMP").is_some() {
                    let manager = ctx.r[0];
                    let mut object_words = Vec::with_capacity(8);
                    for index in 0..8 {
                        object_words.push(memory.read_u32(0, manager.wrapping_add(index * 4)));
                    }
                    eprintln!(
                        "manager: f{} at={manager:#010X} {object_words:08X?}",
                        self.frames
                    );
                    let object = memory.read_u32(0, manager.wrapping_add(8));
                    if (0x0800_0000..0x0880_0000).contains(&object) {
                        let mut fields = Vec::with_capacity(8);
                        for index in 0..8 {
                            fields.push(memory.read_u32(0, object.wrapping_add(index * 4)));
                        }
                        let vtable = memory.read_u32(0, object);
                        let mut methods = Vec::with_capacity(8);
                        for index in 0..8 {
                            methods.push(memory.read_u32(0, vtable.wrapping_add(index * 4)));
                        }
                        eprintln!(
                        "resolver: f{} object={object:#010X} {fields:08X?} vtable={vtable:#010X} {methods:08X?}",
                        self.frames
                    );
                    }
                }
                if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
                    // The start entry's remaining arguments are on the stack: param_5 is the
                    // start position, param_6 the loop flag, param_7 the option bitmap.
                    let sp = ctx.r[13];
                    let opt0 = memory.read_u32(0, sp);
                    let opt1 = memory.read_u32(0, sp.wrapping_add(4));
                    let opt2 = memory.read_u32(0, sp.wrapping_add(8));
                    // param_7 may be a pointer to the call's extra parameters rather than a
                    // bitmap; if it points at the guest stack, show what the caller put there.
                    let mut extra = String::new();
                    if (0x0FF0_0000..0x1000_0000).contains(&opt2) {
                        for step in 0..12u32 {
                            let word = memory.read_u32(0, opt2.wrapping_add(step * 4));
                            extra.push_str(&format!(" {word:#010X}"));
                        }
                    }
                    eprintln!(
                    "start: f{} ch={} slot={:#010X} voice={:#010X} r0={:#010X} r2={:#010X} r3={:#010X} opt0={:#010X} opt1={:#010X} opt2={:#010X} lr={:#010X}{}",
                    self.frames,
                    channel.map_or(u32::MAX, |channel| channel as u32),
                    ctx.r[1],
                    start_voice,
                    ctx.r[0],
                    ctx.r[2],
                    ctx.r[3],
                    opt0,
                    opt1,
                    opt2,
                    ctx.r[14],
                    extra
                );
                }
            }
            // The voice's base level, before the per-song wave multiplier.
            0x0026CBE0 => {
                self.set_engine_volume(ctx.r[0], volume);
            }
            // Release of the slot this host is playing: the stream is over.
            0x0026CCB4 => {
                if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
                    let channel = Self::channel_of(ctx.r[0]);
                    eprintln!(
                    "release: f{} ch={} slot={:#010X} stream_slot={:#010X} r1={:#010X} lr={:#010X}",
                    self.frames,
                    channel.map_or(u32::MAX, |channel| channel as u32),
                    ctx.r[0],
                    self.stream_slot,
                    ctx.r[1],
                    ctx.r[14]
                );
                }
                // The release names the slot whose voice is gone; a wave playing on that engine
                // channel stops with it. The stream channel keeps its own handling below.
                if let Some(channel) = Self::channel_of(ctx.r[0]) {
                    self.slot_voice[channel] = 0;
                    self.stop_channel_sound(channel);
                    // The stream this channel plays through stops with the voice, exactly as the
                    // music channel's does: the release is the game's "stop".
                    self.stop_channel_stream(channel);
                }
            }
            // The sound request funnel: r1 = sound id, one path for streams and effects
            // alike. This is the game logic saying "play this", and r14 is the caller.
            0x002AD48C => {
                if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
                    eprintln!(
                        "request: f{} id={:#010X} r2={:#010X} r3={:#010X} lr={:#010X}",
                        self.frames, ctx.r[1], ctx.r[2], ctx.r[3], ctx.r[14]
                    );
                }
            }
            // The engine's sound update: the frame on which it processes the channel commands
            // the title queued. Streams the host decoded start here, on the engine's schedule.
            0x0010F2C4 => {
                self.flush_pending_streams();
            }
            // The engine's per-channel pause: r1 = 1 pause / 0 resume, r2 = channel.
            0x002E58F4 => {
                if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
                    eprintln!(
                    "pause: f{} entry={address:#010X} r0={:#010X} r1={} r2={:#010X} lr={:#010X}",
                    self.frames, ctx.r[0], ctx.r[1], ctx.r[2], ctx.r[14]
                );
                }
                // The host's sound on that engine channel follows the same pause: the engine
                // pauses the channel, not one voice, so a decoded wave obeys it too.
                let channel = ctx.r[2] as usize;
                if channel < 15 {
                    let host = self.channel_sounds[channel]
                        .as_ref()
                        .map(|play| play.host)
                        .or_else(|| {
                            self.channel_streams[channel]
                                .as_ref()
                                .map(|stream| stream.host)
                        });
                    if let Some(host) = host {
                        let paused = ctx.r[1] != 0;
                        if self.audio.channels[host].paused != paused {
                            self.audio.channels[host].paused = paused;
                            if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
                                eprintln!(
                                    "wave: f{} ch{} {} by the engine",
                                    self.frames,
                                    channel,
                                    if paused { "paused" } else { "resumed" }
                                );
                            }
                        }
                    }
                }
            }
            // The title's own pause and resume of the sound it is playing. These fire on the
            // decision, not on the pause byte the engine later stores.
            0x002EC0A4 | 0x002EBF7C => {
                // A pause only applies to a stream that is playing; the title also pauses
                // the channel when nothing is on it, and that pause must not mute the next
                // sound that starts.
                // A title pause covers every sound the title is playing, not one channel, so
                // every host channel follows it. New sounds start unpaused because set_stream
                // clears the flag.
                let paused = address == 0x002EC0A4;
                let mut changed = 0;
                for channel in self.audio.channels.iter_mut() {
                    if channel.player.is_some() && channel.paused != paused {
                        channel.paused = paused;
                        changed += 1;
                    }
                }
                if changed > 0 {
                    eprintln!(
                        "sound: f{} title {} the sound on {changed} channel(s)",
                        self.frames,
                        if paused { "paused" } else { "resumed" }
                    );
                }
            }
            _ => {}
        }
        if std::env::var_os("MIRAI_SOUND_LOG").is_some() {
            eprintln!(
            "hook: f={} entry={address:#010X} r0={:#010X} r1={:#010X} r2={:#010X} voice={start_voice:#010X}",
            self.frames, ctx.r[0], ctx.r[1], ctx.r[2]
        );
        }
    }
    /// Starts the parked player when the title assigns the stream's voice. When the
    /// title read the stream from somewhere other than its first sample (a chart offset,
    /// or a menu previewing the middle of a track), the player is rebuilt at that sample
    /// so the music lines up with the game instead of replaying the intro.
    /// A title that parses the level-3 image itself reads stream bytes by dump offset, with no
    /// open of its own. A `CSTM` header in such a read is enough to name the file through
    /// the RomFS tree, which is what turns it into a host-played stream.
    /// The image-read counterpart of the zeroing in `file_read`: the title's own stream read
    /// keeps its header but loses the sample bytes the host is about to play.
    fn host_stream_image_read(&mut self, read_start: u64, _bytes: &mut [u8]) {
        // MIRAI_READ_TRACE=<from>-<to>: print every ROM image read in that frame window,
        // so a stream's pre-buffering before its start entry can be seen.
        if let Some(window) = std::env::var_os("MIRAI_READ_TRACE") {
            let window = window.to_string_lossy().into_owned();
            if let Some((from, to)) = window.split_once('-') {
                let from = from.trim().parse::<u64>().ok();
                let to = to.trim().parse::<u64>().ok();
                if let (Some(from), Some(to)) = (from, to) {
                    if (from..=to).contains(&self.frames) {
                        eprintln!(
                            "readtrace: f{} start={read_start:#X} end={:#X} len={}",
                            self.frames,
                            read_start.saturating_add(_bytes.len() as u64),
                            _bytes.len()
                        );
                    }
                }
            }
        }
    }

    /// fs:USER OpenFileDirectly (0x08030204): the title's own RomFS, by image or by path.
    /// Archive 0x3 is SelfNCCH: an all-zero 0xC-byte binary path means "the main CXI's
    /// RomFS level-3 image as one file", which is what the title parses itself. Archive
    /// 0x2345678A is the same NCCH named the other way, and a real path there asks for one
    /// file out of it. The title asks for one on the way into the room, and refusing it
    /// left whatever that load was for unread.
    fn open_file_directly(
        &mut self,
        buffer: &CommandBuffer,
        memory: &mut Memory,
        ctx: &mut Context,
    ) {
        let archive = buffer.get(memory, 2);
        let path_type = buffer.get(memory, 5);
        let path_size = buffer.get(memory, 6);
        let path_pointer = buffer.get(memory, 12);
        let path = decode_path(memory, path_type, path_size, path_pointer);
        let zero_path = path_type == 2
            && path_size == 0xC
            && memory.peek(path_pointer, 0xC).iter().all(|&byte| byte == 0);
        if self.romfs.is_none() {
            eprintln!("fs:USER OpenFileDirectly: no RomFS (archive={archive:#010X} path={path:?})");
            buffer.fail(memory, 0x0803, NOT_SERVED);
            ctx.r[0] = 0;
            return;
        }
        // a 20-byte binary path is a SelfNCCHFilePath: a type word and an ExeFS name
        // (`archive_selfncch.cpp:20-30`). Type 0 asks for the RomFS level-3 image, which is
        // the same file the zero path asks for; type 2 names a file in the ExeFS
        if path_type == 2 && path_size == 0x14 {
            let raw = memory.peek(path_pointer, 0x14);
            let kind = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            let name: String = raw[4..]
                .iter()
                .take_while(|&&byte| byte != 0)
                .map(|&byte| byte as char)
                .collect();
            match kind {
                0 => {
                    eprintln!("fs:USER OpenFileDirectly: the RomFS image, by its SelfNCCH path");
                    let handle = self.create(Object::RomFsImage);
                    buffer.reply_with_handle(memory, 0x0803, handle);
                    ctx.r[0] = 0;
                    return;
                }
                2 => {
                    // ExeFS: the only file the dump keeps is the code, which the title never
                    // opens this way, so everything else answers "not there" like a console
                    eprintln!("fs:USER OpenFileDirectly: ExeFS {name:?} is not served");
                    buffer.fail(memory, 0x0803, FS_NOT_FOUND);
                    ctx.r[0] = 0;
                    return;
                }
                other => {
                    eprintln!("fs:USER OpenFileDirectly: SelfNCCH file type {other} is not served");
                    buffer.fail(memory, 0x0803, NOT_SERVED);
                    ctx.r[0] = 0;
                    return;
                }
            }
        }
        if !zero_path {
            let found = self
                .romfs
                .as_ref()
                .and_then(|romfs| romfs.title.romfs.as_ref())
                .and_then(|tree| tree.lookup(&path).ok());
            let Some(entry) = found else {
                eprintln!("fs:USER OpenFileDirectly: {path} is not in the RomFS (archive={archive:#010X})");
                buffer.fail(memory, 0x0803, FS_NOT_FOUND);
                ctx.r[0] = 0;
                return;
            };
            eprintln!(
                "fs:USER OpenFileDirectly: {path} from the NCCH ({} bytes)",
                entry.data_size
            );
            let handle = self.create(Object::RomFsFile { path });
            buffer.reply_with_handle(memory, 0x0803, handle);
            ctx.r[0] = 0;
            return;
        }
        if archive != 3 {
            eprintln!("fs:USER OpenFileDirectly: not served (archive={archive:#010X} path type={path_type} size={path_size})");
            buffer.fail(memory, 0x0803, NOT_SERVED);
            ctx.r[0] = 0;
            return;
        }
        let handle = self.create(Object::RomFsImage);
        buffer.reply_with_handle(memory, 0x0803, handle);
        ctx.r[0] = 0;
    }

    /// file:FILE Read (0x080200C2): u64 offset, size, then a writable static buffer as
    /// `(size << 14) | 2` and its pointer. A RomFS session reads the whole image; a file
    /// session reads the archive's bytes, short at the end like a console
    fn file_read(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        if let Some(wanted) = std::env::var_os("MIRAI_FILE_LOG") {
            let wanted = wanted.to_string_lossy();
            let handle = ctx.r[0];
            let offset = buffer.get(memory, 1) as u64 | ((buffer.get(memory, 2) as u64) << 32);
            let size = buffer.get(memory, 3);
            if wanted == "*"
                || wanted
                    .split(',')
                    .any(|one| one.trim().parse::<u32>().ok() == Some(handle))
            {
                eprintln!(
                    "file: f{} read handle={handle:#X} offset={offset} size={size}",
                    self.frames
                );
            }
        }
        let offset = buffer.get(memory, 1) as u64 | ((buffer.get(memory, 2) as u64) << 32);
        let size = buffer.get(memory, 3) as usize;
        let pointer = buffer.get(memory, 5);
        if std::env::var_os("MIRAI_FILE_DEST").is_some() {
            eprintln!(
                "filedest: f{} handle={:#X} offset={offset:#X} size={size} dest={pointer:#010X}",
                self.frames, ctx.r[0]
            );
        }
        let bytes = match self.get(ctx.r[0]).cloned() {
            Some(Object::RomFsImage) => {
                match self.romfs.as_ref().map(|romfs| romfs.read(offset, size)) {
                    Some(Some(mut bytes)) => {
                        let read_start = self
                            .romfs
                            .as_ref()
                            .map(|romfs| romfs.offset + offset)
                            .unwrap_or(offset);
                        if std::env::var_os("MIRAI_SOUND_STACK").is_some() {
                            let mut at = ctx.r[13];
                            let mut words = Vec::new();
                            let mut big = Vec::new();
                            for _ in 0..96 {
                                let word = memory.read_u32(0, at);
                                if (0x0010_0000..0x0044_C000).contains(&word) {
                                    words.push(word);
                                } else if word >= 0x0600_0000 {
                                    big.push(word);
                                }
                                at = at.wrapping_add(4);
                            }
                            big.dedup();
                            eprintln!(
                            "stream_stack: f{} offset={:#X} sp={:#010X} code={:08X?} big={:08X?}",
                            self.frames, offset, ctx.r[13], words, big
                        );
                        }
                        self.host_stream_image_read(read_start, &mut bytes);
                        bytes
                    }
                    _ => {
                        buffer.fail(memory, 0x0802, NOT_SERVED);
                        ctx.r[0] = 0;
                        return;
                    }
                }
            }
            Some(Object::RomFsFile { path }) => {
                let bytes = self.romfs.as_ref().and_then(|romfs| {
                    let entry = romfs.title.romfs.as_ref()?.lookup(&path).ok()?;
                    romfs.title.read_romfs(&entry, offset, size)
                });
                match bytes {
                    Some(bytes) => bytes,
                    None => {
                        buffer.fail(memory, 0x0802, FS_NOT_FOUND);
                        ctx.r[0] = 0;
                        return;
                    }
                }
            }
            Some(Object::File { archive, path }) => {
                let data = self
                    .archives
                    .get(&archive)
                    .and_then(|store| store.files.get(&path));
                match data {
                    Some(data) => {
                        let start = (offset as usize).min(data.len());
                        let end = start.saturating_add(size).min(data.len());
                        data[start..end].to_vec()
                    }
                    None => {
                        buffer.fail(memory, 0x0802, FS_NOT_FOUND);
                        ctx.r[0] = 0;
                        return;
                    }
                }
            }
            _ => {
                buffer.fail(memory, 0x0802, NOT_SERVED);
                ctx.r[0] = 0;
                return;
            }
        };
        memory.write(ctx.r[15], pointer, &bytes);
        if std::env::var_os("MIRAI_FS").is_some() {
            let name = match self.get(ctx.r[0]).cloned() {
                Some(Object::File { path, .. }) => path,
                _ => "<romfs>".to_string(),
            };
            eprintln!(
                "fs read: f{} {name} off={offset:#X} size={size} gave={} at={:#010X}",
                self.frames,
                bytes.len(),
                pointer
            );
        }
        buffer.reply(memory, 0x0802, &[bytes.len() as u32]);
        ctx.r[0] = 0;
    }

    /// file:FILE Write (0x08030102): u64 offset, size, flags, then a readable static buffer
    /// and its pointer. Writes past the end grow the file, as a real one would
    fn file_write(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        let offset = buffer.get(memory, 1) as u64 | ((buffer.get(memory, 2) as u64) << 32);
        let size = buffer.get(memory, 3) as usize;
        let pointer = buffer.get(memory, 6);
        let file = self.get(ctx.r[0]).cloned();
        ctx.r[0] = 0;
        let Some(Object::File { archive, path }) = file else {
            buffer.fail(memory, 0x0803, NOT_SERVED);
            return;
        };
        let Some(store) = self.archives.get_mut(&archive) else {
            buffer.fail(memory, 0x0803, FS_ARCHIVE_NOT_MOUNTED);
            return;
        };
        let Some(old) = store.files.get(&path) else {
            buffer.fail(memory, 0x0803, FS_NOT_FOUND);
            return;
        };
        // Use the same size limit as CreateFile; validate the range before touching guest memory.
        if offset.saturating_add(size as u64) > MAX_ARCHIVE_FILE_SIZE {
            buffer.fail(memory, 0x0803, FS_IO_ERROR);
            return;
        }
        let bytes = memory.peek(pointer, size);
        let start = offset as usize;
        let written = bytes.len();
        let data = if start == 0 && written >= old.len() {
            bytes
        } else {
            let mut data = old.clone();
            data.resize(data.len().max(start + written), 0);
            data[start..start + written].copy_from_slice(&bytes);
            data
        };
        if let Err(error) = store.put(&path, data) {
            eprintln!("archive: cannot write {path}: {error}");
            buffer.fail(memory, 0x0803, FS_IO_ERROR);
            return;
        }
        buffer.reply(memory, 0x0803, &[written as u32]);
    }

    /// file:FILE GetSize (0x08040000): the reply carries a u64, the RomFS image's length for
    /// an image session and the file's own for an archive file
    fn file_get_size(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        let length = match self.get(ctx.r[0]).cloned() {
            Some(Object::RomFsImage) => self.romfs.as_ref().map(|romfs| romfs.length),
            Some(Object::RomFsFile { path }) => self
                .romfs
                .as_ref()
                .and_then(|romfs| romfs.title.romfs.as_ref()?.lookup(&path).ok())
                .map(|entry| entry.data_size),
            Some(Object::File { archive, path }) => self
                .archives
                .get(&archive)
                .and_then(|store| store.files.get(&path))
                .map(|data| data.len() as u64),
            _ => None,
        };
        let Some(length) = length else {
            buffer.fail(memory, 0x0804, NOT_SERVED);
            ctx.r[0] = 0;
            return;
        };
        buffer.reply(memory, 0x0804, &[length as u32, (length >> 32) as u32]);
        ctx.r[0] = 0;
    }

    /// fs:USER OpenDirectory (0x080B): prints what the title asks to list, until the host
    /// serves directory listings
    fn probe_open_directory(
        &mut self,
        buffer: &CommandBuffer,
        memory: &mut Memory,
        ctx: &mut Context,
    ) {
        if self.directories_probed < 8 {
            self.directories_probed += 1;
            let words: Vec<String> = (1..=6)
                .map(|i| format!("w{i}={:#010X}", buffer.get(memory, i)))
                .collect();
            let descriptor = buffer.get(memory, 5);
            let address = buffer.get(memory, 6);
            let size = (descriptor >> 14) & 0xFFFF;
            let bytes = memory.peek(address & !3, (size as usize).clamp(16, 64));
            let text: String = bytes
                .iter()
                .map(|&byte| {
                    if (0x20..0x7F).contains(&byte) {
                        byte as char
                    } else {
                        '.'
                    }
                })
                .collect();
            eprintln!(
                "opendir: {} buffer={address:#010X} size={size:#X} bytes={} | {text}",
                words.join(" "),
                bytes
                    .iter()
                    .map(|byte| format!("{byte:02X}"))
                    .collect::<String>()
            );
        }
        buffer.fail(memory, 0x080B, FS_NOT_FOUND);
        ctx.r[0] = 0;
    }

    /// file:FILE Close (0x08080000): drop the session the caller handed back
    fn file_close(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        // Closing a stream session says nothing about playback: the title keeps the image
        // handle open for the whole session and stops the stream by releasing its voice
        // (`0x00807E98`), which is where the host listens.
        let object = match self.get(ctx.r[0]) {
            Some(Object::RomFsFile { path }) => format!("RomFsFile({path})"),
            Some(Object::RomFsImage) => "RomFsImage".to_owned(),
            Some(other) => format!("{other:?}"),
            None => "invalid handle".to_owned(),
        };
        eprintln!(
            "file:FILE close handle={:#010X} {object}; host stream={:?}",
            ctx.r[0],
            self.audio
                .channels
                .iter()
                .filter(|channel| channel.player.is_some())
                .count()
        );
        self.close(ctx.r[0]);
        buffer.reply(memory, 0x0808, &[]);
        ctx.r[0] = 0;
    }

    /// file:FILE OpenLinkFile (0x080C0000): hand out a second handle onto the same file
    fn file_open_link(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        let link = match self.get(ctx.r[0]).cloned() {
            Some(object @ (Object::File { .. } | Object::RomFsImage)) => self.create(object),
            _ => {
                buffer.fail(memory, 0x080C, NOT_SERVED);
                ctx.r[0] = 0;
                return;
            }
        };
        buffer.reply_with_handle(memory, 0x080C, link);
        ctx.r[0] = 0;
    }
    /// APT:GetLockHandle (0x00010040): the applet lock, the applet attributes and the manager
    /// state flags. The title's wrapper (0x122C18) reads word 2 as the attributes, word 3 as
    /// the state and word 5 as the handle
    fn apt_get_lock_handle(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let handle = match self.apt.lock {
            Some(handle) => handle,
            None => {
                let handle = self.create(Object::Mutex { owner: 0, count: 0 });
                self.apt.lock = Some(handle);
                handle
            }
        };
        // attributes, state (no power button, no close request), the reserved word, handle
        buffer.reply(memory, 0x0001, &[0, 0, 0, handle]);
    }

    /// APT:Initialize (0x00020080): the two events the applet manager signals, notification
    /// first and resume second, behind a "four words translate" descriptor
    fn apt_initialize(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let notify = match self.apt.notify {
            Some(handle) => handle,
            None => {
                let handle = self.create(Object::Event { signaled: false });
                self.apt.notify = Some(handle);
                handle
            }
        };
        let resume = match self.apt.resume {
            Some(handle) => handle,
            None => {
                let handle = self.create(Object::Event { signaled: false });
                self.apt.resume = Some(handle);
                handle
            }
        };
        // `MIRAI_APT_TRACE`: name the two handles the title will wait on, so a run that parks
        // on one of them can be read without guessing which is which
        if std::env::var_os("MIRAI_APT_TRACE").is_some() {
            eprintln!("apt_initialize: notify={notify:#06X} resume={resume:#06X}");
        }
        buffer.reply(memory, 0x0002, &[0x0400_0000, notify, resume]);
        // APT wakes a title it has just registered with a Wakeup parameter, not with a bare
        // event signal (`applet_manager.cpp:421-436`): the title's notification handler
        // receives the parameter and only then finishes its startup. Queue it here, so the
        // first APT:ReceiveParameter the title issues gets an answer instead of "no data".
        self.apt.parameter = Some(Parameter {
            sender: 0,
            signal: SIGNAL_WAKEUP,
            data: Vec::new(),
            object: None,
        });
        // The applet manager resumes the title as it finishes initialising: that resume is the
        // first notification a booting title receives, and the title's client library holds the
        // applet lock until it arrives (0x137DC4 releases it). A host that hands out the event
        // and never signals it parks the title's notification thread, and with it the boot.
        if let Some(Object::Event { signaled }) = self.get_mut(resume) {
            *signaled = true;
        }
    }

    /// APT:ReceiveParameter (0x000D0080) and APT:GlanceParameter (0x000E0080): hand over the
    /// parameter the applet manager queued, or say there is none. The reply is the one
    /// `apt.cpp:511-535` builds: result, sender, signal, buffer size, then the buffer itself.
    fn apt_parameter(
        &mut self,
        buffer: &CommandBuffer,
        memory: &mut Memory,
        tls: u32,
        consume: bool,
    ) {
        let command = buffer.command(memory);
        let capacity = memory.read_u32(buffer.pc, tls + 0x180) >> 14;
        let address = memory.read_u32(buffer.pc, tls + 0x184);
        // `MIRAI_APT_DUMP`: what the title asks for when it takes a parameter, and what it
        // left in the buffer it hands over. A title that keeps taking parameters and keeps
        // getting "none" is told apart from one taking a parameter it cannot use by this line
        if std::env::var_os("MIRAI_APT_DUMP").is_some() {
            let words: Vec<u32> = (1..8).map(|word| buffer.get(memory, word)).collect();
            let bytes = if address != 0 {
                memory.peek(address, capacity.min(0x20) as usize)
            } else {
                Vec::new()
            };
            eprintln!(
                "apt: parameter cmd={command:#06X} consume={consume} queued={} words={words:08X?} buffer={bytes:02X?}",
                self.apt.parameter.is_some(),
            );
        }
        let wanted = if address == 0 {
            0
        } else {
            buffer.get(memory, 2).min(capacity) as usize
        };
        let Some(parameter) = self.apt.parameter.clone() else {
            // While the keyboard is open the title's ReceiveParameter is waiting for the
            // applet's result: the console's APT does not answer "no data" here. Hold the
            // thread until the keyboard closes and then hand it the parameter.
            if consume && self.apt.keyboard.is_some() && self.apt.pending_receive.is_none() {
                let wake = match self.apt.receive_event {
                    Some(handle) => handle,
                    None => {
                        let handle = self.create(Object::Event { signaled: false });
                        self.apt.receive_event = Some(handle);
                        handle
                    }
                };
                if std::env::var_os("MIRAI_APT_TRACE").is_some() {
                    eprintln!(
                        "apt: receive waits for the keyboard, thread {:#06X}",
                        self.current_thread
                    );
                }
                self.apt.pending_receive = Some(PendingReceive {
                    base: buffer.base,
                    pc: buffer.pc,
                    command,
                    address,
                    wanted,
                });
                self.blocked = Some((
                    self.current_thread,
                    Wait {
                        handles: vec![wake],
                        all: false,
                        until: None,
                        address: None,
                    },
                ));
                return;
            }
            buffer.fail(memory, command, APT_NO_PARAMETER);
            return;
        };
        if consume {
            self.apt.parameter = None;
        }
        // The receiver specifies the result address in TLS static buffer 0. Keyboard text is in
        // the shared block, but the game also needs to read the confirm button, text offset and
        // length from here before it accepts the name.
        self.apt_deliver(buffer, memory, command, &parameter, address, wanted);
    }

    /// Writes one parameter into the reply of a title's Receive/Glance, moving the parameter's
    /// object to the caller and placing the static buffer behind it (`apt.cpp:511-535`).
    fn apt_deliver(
        &mut self,
        buffer: &CommandBuffer,
        memory: &mut Memory,
        command: u16,
        parameter: &Parameter,
        address: u32,
        wanted: usize,
    ) {
        let length = parameter.data.len().min(wanted);
        if length > 0 {
            memory.write(buffer.pc, address, &parameter.data[..length]);
        }
        // A reply that carries an object hands the caller its own handle for it, as the IPC
        // translation of the console does for every reply's moved handles.
        let object = parameter.object.clone().map(|object| self.create(object));
        buffer.reply(
            memory,
            command,
            &[parameter.sender, parameter.signal, length as u32],
        );
        buffer.set(memory, 0, CommandBuffer::header(command, 4, 4));
        buffer.set(memory, 5, 0x0200_0000); // one move handle
        buffer.set(memory, 6, object.unwrap_or(0));
        buffer.set(memory, 7, ((length as u32) << 14) | 2);
        buffer.set(memory, 8, address);
    }

    /// APT:IsRegistered (0x00090080): is that library applet loaded. A title asks this between
    /// PrepareToStartLibraryApplet and SendParameter, and asks again every frame until the
    /// answer is true (`0x00138200` is the loop), so a host whose default answer is "success
    /// with no data" stops the title on the very frame the user first asks for the keyboard.
    fn apt_is_registered(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let applet = buffer.get(memory, 1);
        let registered = self.apt.prepared.contains(&applet);
        buffer.reply(memory, 0x0009, &[u32::from(registered)]);
    }

    /// APT:InquireNotification (0x000B0040): the notification the applet manager is holding for
    /// the calling program, which taking it clears (`applet_manager.cpp:524-537`). The answer is
    /// one word: `Notification::None` (0) when nothing happened, otherwise the signal type of
    /// whatever the applet did last (`applet_manager.h`, `enum class Notification`).
    fn apt_inquire_notification(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let notification = std::mem::take(&mut self.apt.notification);
        if std::env::var_os("MIRAI_APT_TRACE").is_some() {
            eprintln!(
                "apt: inquire notification {notification:#X} to {:#06X}",
                buffer.get(memory, 1)
            );
        }
        buffer.reply(memory, 0x000B, &[notification]);
    }

    /// APT:PrepareToStartLibraryApplet (0x00180080): load a library applet. Being loaded is what
    /// `IsRegistered` answers for (`applet_manager.cpp:447-453`), and the title waits for that
    /// answer before it starts the applet and waits for it to finish. Every applet is therefore
    /// registered here, including the ones this host does not draw: the error applet is a
    /// dialog the title only needs to be told has closed, and a host that never registers it
    /// leaves the title asking forever.
    fn apt_prepare_library_applet(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let applet = buffer.get(memory, 1);
        self.apt.prepared.insert(applet);
        buffer.reply(memory, 0x0018, &[0]);
    }

    /// APT:SendParameter (0x000C0080): sender, destination, signal, size, the object, then the
    /// parameter buffer behind its descriptor. The applet reads it when it starts, so keep it.
    fn apt_send_parameter(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let command = buffer.command(memory);
        let sender = buffer.get(memory, 1);
        let destination = buffer.get(memory, 2);
        let signal = buffer.get(memory, 3);
        let size = buffer.get(memory, 4) as usize;
        let object = buffer.get(memory, 6);
        // the translate section is the handle descriptor and handle, then the static buffer
        // pair: the descriptor (size and handle flag), then the address.
        let (_, address) = buffer.static_buffer(memory);
        // the software keyboard's parameter is 0x400 bytes; anything larger is a parameter
        // this host is not modelling, and reading it would only cost a copy
        let mut payload = vec![0u8; size.min(0x1000)];
        memory.read(buffer.pc, address, &mut payload);
        if std::env::var_os("MIRAI_APT_TRACE").is_some() {
            let words: Vec<String> = (1..=8)
                .map(|i| format!("{:#010X}", buffer.get(memory, i)))
                .collect();
            eprintln!(
                "apt: send {sender:#06X}->{destination:#06X} signal={signal} size={size:#X} words={words:?} payload={:02X?}",
                &payload[..payload.len().min(0x20)]
            );
        }
        let photo_parameter =
            (destination == PHOTO_SELECTOR && signal == SIGNAL_REQUEST).then(|| payload.clone());
        let capture_size = capture_block_size(&payload);
        self.apt.message = Some(Message { payload, object });
        // The software keyboard answers the title's Request before it is started: a Response
        // carrying an empty buffer and a capture shared block sized from the request's first
        // word (`swkbd.cpp:22-45`). The title maps that block and sends its capture info before
        // it starts the keyboard. A host answering with the closing parameter instead leaves
        // the title's applet state machine half-way on the next keyboard.
        if is_software_keyboard(destination) && signal == SIGNAL_REQUEST {
            self.apt.notification = 0;
            self.apt.parameter = Some(Parameter {
                sender: destination,
                signal: SIGNAL_RESPONSE,
                data: Vec::new(),
                object: Some(Object::MemoryBlock {
                    size: capture_size,
                    mapped: None,
                }),
            });
            if let Some(resume) = self.apt.resume {
                if let Some(Object::Event { signaled }) = self.get_mut(resume) {
                    *signaled = true;
                }
            }
        }
        if let Some(parameter) = photo_parameter {
            // The Photo Selector is a library applet this host does not draw. The title hands it
            // the request, then waits for a parameter back before it takes the capture buffer
            // and calls `StartLibraryApplet`; a host that never answers leaves the title on a
            // blank screen. Answer the way `CloseLibraryApplet` reports a finished applet: the
            // parameter goes into the queue with `WakeupByExit` and the resume event wakes the
            // waiting thread. The applet stays registered until it is actually started.
            self.apt.notification = 0;
            self.apt.parameter = Some(Parameter {
                sender: destination,
                signal: SIGNAL_WAKEUP_BY_EXIT,
                data: parameter,
                object: None,
            });
            if let Some(resume) = self.apt.resume {
                if let Some(Object::Event { signaled }) = self.get_mut(resume) {
                    *signaled = true;
                }
            }
        }
        buffer.reply(memory, command, &[0]);
    }

    fn request_photo_album(&mut self) {
        self.photo_album_requested = true;
    }

    pub fn take_photo_album(&mut self) -> Option<std::path::PathBuf> {
        if !std::mem::take(&mut self.photo_album_requested) {
            return None;
        }
        self.archive_root.clone()
    }

    pub fn export_photos(root: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
        archive::export_photos(root)
    }

    /// APT:StartLibraryApplet (0x001E0080): applet id, buffer size, the object, then the
    /// static buffer. The software keyboard is the applet this host answers for: it takes the
    /// parameter the title sent, and exits with that parameter carrying the text the user
    /// typed. The title reads the text out of the shared block and the result out of the
    /// config (`swkbd.cpp:110-163`).
    fn apt_start_library_applet(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let applet = buffer.get(memory, 1);
        // applet id, buffer size, the object handle, then the static buffer the applet starts on
        let size = buffer.get(memory, 2) as usize;
        let (_, address) = buffer.static_buffer(memory);
        // handle descriptors come before their handles: w3 is this request's one-handle
        // descriptor, w4 is the handle of the memory block the keyboard writes into
        let object = buffer.get(memory, 4);
        // the memory block the applet types into, read before the reply: answering wipes the
        // words the request left there
        let block = Some(object)
            .filter(|handle| matches!(self.get(*handle), Some(Object::MemoryBlock { .. })));
        if std::env::var_os("MIRAI_APT_TRACE").is_some() {
            let words: Vec<String> = (1..=8)
                .map(|i| format!("{:#010X}", buffer.get(memory, i)))
                .collect();
            eprintln!(
                "apt: start applet words={words:?} size={size:#X} at {address:#010X} block={block:#?} labels=[{}|{}]",
                self.label(buffer.get(memory, 3)),
                self.label(object)
            );
        }
        buffer.reply(memory, 0x001E, &[0]);
        // the console hands the applet its configuration in the start call's own buffer
        // (`applet_manager.cpp:685-702` sends it as the Wakeup parameter's buffer), so read
        // that one first and fall back to whatever `SendParameter` left behind
        let mut config = if size > 0 && address != 0 {
            let mut config = vec![0u8; size.min(0x1000)];
            memory.read(buffer.pc, address, &mut config);
            config
        } else {
            match self.apt.message.take() {
                Some(message) => message.payload,
                None => {
                    eprintln!("apt: applet {applet:#06X} was started without a parameter to read");
                    Vec::new()
                }
            }
        };
        if !is_software_keyboard(applet) {
            // Every other library applet is a dialog the user closes: the error applet being the
            // one this title reaches on paths a host has no network for. A host that runs none of
            // them has to answer the title the way a closed dialog would, or the title waits for
            // a program that will never run. The parameter comes back as the title left it, which
            // is what "the dialog closed with nothing to report" looks like.
            if std::env::var_os("MIRAI_APT_TRACE").is_some() {
                eprintln!("apt: applet {applet:#06X} closed at once with its own parameter back");
            }
            if applet == PHOTO_SELECTOR {
                // the photo album: this host draws no applet browser, it hands the pictures to
                // the album export instead
                self.request_photo_album();
            }
            self.applet_exited(memory, applet, config);
            return;
        }
        // the memory block the applet types into: the console's applet gets it as a handle and
        // maps it in its own process, so the handle is what matters here, not an address
        let block = block.or_else(|| {
            self.apt
                .message
                .as_ref()
                .map(|message| message.object)
                .filter(|handle| matches!(self.get(*handle), Some(Object::MemoryBlock { .. })))
        });
        // The block the keyboard types into: the title filled it with the name it already holds
        // at `initial_text_offset`. With a real configuration and a block to write in, the
        // keyboard has somewhere to put the text, so it stays open and the window takes the
        // characters. Without them there is nothing the user could type into, and the applet
        // answers at once with the name unchanged.
        if std::env::var_os("MIRAI_APT_TRACE").is_some() {
            eprintln!(
                "apt: start block={block:#?} config={:#X} expected={KEYBOARD_CONFIG:#X}",
                config.len()
            );
        }
        if let (Some(block), true) = (block, config.len() == KEYBOARD_CONFIG) {
            let initial = config_word(&config, 0x120);
            let mapped = self.memory_block_address(block);
            self.apt.keyboard = Some(Keyboard {
                config,
                block,
                text: mapped.map_or_else(String::new, |address| {
                    start_text(memory, buffer.pc, address.wrapping_add(initial))
                }),
            });
            if std::env::var_os("MIRAI_APT_TRACE").is_some() {
                let text = self
                    .apt
                    .keyboard
                    .as_ref()
                    .map_or("", |keyboard| keyboard.text.as_str());
                eprintln!(
                    "apt: keyboard open, block {block:#06X} at {mapped:#?} + {initial:#X}, text {text:?}"
                );
            }
            return;
        }
        // The block the keyboard types into: the title filled it with the name it already
        // holds at `initial_text_offset`, so "the one button was clicked" means that text
        // comes back unchanged, and the title is told so through the config it gets back.
        if let (Some(block), true) = (block, config.len() >= 0x14A) {
            let address = self.memory_block_address(block);
            if let Some(address) = address {
                let initial = config_word(&config, 0x120);
                let text = address.wrapping_add(initial);
                let length = utf16_length(memory, buffer.pc, text).min(0x1000);
                if std::env::var_os("MIRAI_APT_TRACE").is_some() {
                    eprintln!(
                        "apt: keyboard at {text:#010X}, {} characters already typed, block {address:#010X} + {initial:#X}",
                        length
                    );
                }
                set_config_word(&mut config, 0x144, initial);
                set_config_half(&mut config, 0x148, length as u16);
                // `SoftwareKeyboardResult::D0Click`: the one button of a one-button keyboard
                set_config_word(&mut config, 0x138, 0);
            }
        }
        self.applet_exited(memory, applet, config);
    }

    /// The software keyboard is done: put the text where the title asked for it, then hand the
    /// applet's result back the way `CloseLibraryApplet` does — the parameter queue holds it
    /// with `WakeupByExit` and the *parameter* event says there is one to take
    /// (`applet_manager.cpp:722-754`). `swkbd.cpp:110-163` is the order: text into the block,
    /// the button that closed it in `return_code`, then the offset and length of the text.
    pub fn keyboard_finish(&mut self, memory: &mut Memory) -> bool {
        let Some(keyboard) = self.apt.keyboard.take() else {
            return false;
        };
        let mut config = keyboard.config;
        let initial = config_word(&config, 0x120);
        let mut units: Vec<u16> = keyboard.text.encode_utf16().collect();
        let length = units.len();
        // the text in the block is a C string of UTF-16, terminator included
        units.push(0);
        let mut bytes = Vec::with_capacity(units.len() * 2);
        for unit in units {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        // Where the text goes: the block the title passed, whether or not it has mapped it yet.
        // An applet maps the block in its own process on the console; this host runs the applet
        // itself, so a block nobody has mapped keeps the text until the title maps it.
        let size = match self.get(keyboard.block) {
            Some(Object::MemoryBlock { size, .. }) => *size as usize,
            _ => 0,
        };
        match self.get(keyboard.block) {
            Some(Object::MemoryBlock {
                mapped: Some(address),
                ..
            }) => {
                memory.write(0, address.wrapping_add(initial), &bytes);
            }
            _ => {
                let contents = self
                    .block_contents
                    .entry(keyboard.block)
                    .or_insert_with(|| vec![0u8; size]);
                let at = initial as usize;
                if at + bytes.len() <= contents.len() {
                    contents[at..at + bytes.len()].copy_from_slice(&bytes);
                }
            }
        }
        set_config_word(&mut config, 0x144, initial);
        set_config_half(&mut config, 0x148, length as u16);
        // which button closed it: the one the title asked for (`swkbd.cpp:119-144`)
        let button = match config_word(&config, 0x04) {
            1 => 1, // DualButton: the left one, "cancel"
            2 => 1, // TripleButton: "I forgot"
            _ => 0, // SingleButton: the only button
        };
        set_config_word(&mut config, 0x138, button);
        if std::env::var_os("MIRAI_APT_TRACE").is_some() {
            eprintln!(
                "apt: keyboard finished with {:?}, {} characters",
                keyboard.text,
                keyboard.text.chars().count()
            );
        }
        self.applet_exited(memory, 0x0401, config);
        true
    }

    /// The text a title is waiting for, while the user types it into the window
    pub fn keyboard_text(&self) -> Option<&str> {
        self.apt
            .keyboard
            .as_ref()
            .map(|keyboard| keyboard.text.as_str())
    }

    /// Replaces everything typed so far, so a text field that edits the whole string (rather
    /// than appending one character at a time) can hand over its result in one go.
    pub fn keyboard_set_text(&mut self, text: String) {
        if let Some(keyboard) = self.apt.keyboard.as_mut() {
            let mut units = 0;
            keyboard.text = text
                .chars()
                .take_while(|ch| {
                    units += ch.len_utf16();
                    units <= KEYBOARD_TEXT_LIMIT
                })
                .collect();
        }
    }

    /// One character the user typed for the title waiting on the keyboard
    pub fn keyboard_typed(&mut self, character: char) {
        if let Some(keyboard) = self.apt.keyboard.as_mut() {
            if keyboard.text.encode_utf16().count() + character.len_utf16() <= KEYBOARD_TEXT_LIMIT {
                keyboard.text.push(character);
            }
        }
    }

    /// The user took the last character back
    pub fn keyboard_backspace(&mut self) {
        if let Some(keyboard) = self.apt.keyboard.as_mut() {
            keyboard.text.pop();
        }
    }

    /// The user gave up on the text: the keyboard closes with what the title came with
    pub fn keyboard_cancel(&mut self, memory: &mut Memory) -> bool {
        self.keyboard_finish(memory)
    }

    /// The applet has finished: its parameter goes into the queue and the parameter event says
    /// there is one to take
    fn applet_exited(&mut self, memory: &mut Memory, applet: u32, config: Vec<u8>) {
        // the slot a library applet held goes free when the applet closes, and a title that
        // finds it still registered waits for a program that will never run (`applet_manager.cpp:1780`)
        self.apt.prepared.remove(&applet);
        let parameter = Parameter {
            sender: applet,
            signal: SIGNAL_WAKEUP_BY_EXIT,
            data: config,
            object: None,
        };
        // A ReceiveParameter that is still waiting for this applet's result takes it directly;
        // the title is not also woken to glance at a queue that would then be empty.
        if let Some(pending) = self.apt.pending_receive.take() {
            let buffer = CommandBuffer {
                base: pending.base,
                pc: pending.pc,
            };
            self.apt_deliver(
                &buffer,
                memory,
                pending.command,
                &parameter,
                pending.address,
                pending.wanted,
            );
            if std::env::var_os("MIRAI_APT_TRACE").is_some() {
                eprintln!("apt: applet {applet:#06X} result handed to the waiting receive");
            }
            if let Some(wake) = self.apt.receive_event {
                if let Some(Object::Event { signaled }) = self.get_mut(wake) {
                    *signaled = true;
                }
            }
            return;
        }
        self.apt.parameter = Some(parameter);
        if let Some(resume) = self.apt.resume {
            if let Some(Object::Event { signaled }) = self.get_mut(resume) {
                *signaled = true;
            }
        }
    }

    /// where a memory block `svcCreateMemoryBlock` made is mapped, if it is
    fn memory_block_address(&self, handle: u32) -> Option<u32> {
        match self.get(handle) {
            Some(Object::MemoryBlock {
                mapped: Some(address),
                ..
            }) => Some(*address),
            _ => None,
        }
    }

    /// cfg:u GetConfig (0x00010082): size, block id, then the mapped buffer behind its
    /// descriptor. The block goes straight into the caller's memory; the reply only carries
    /// the result and the descriptor back (`cfg.cpp:643-654`).
    ///
    /// The console always hands back exactly `size` bytes of the block: a block it does not
    /// model still exists in the savegame, with zeros in it. Answering "not found" instead
    /// stops the title where a console carries on, so the host fills zeros and says so in the
    /// log.
    fn cfg_get_config(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let size = buffer.get(memory, 1);
        let block = buffer.get(memory, 2);
        let descriptor = buffer.get(memory, 3);
        let address = buffer.get(memory, 4);
        let mut data = vec![0u8; size as usize];
        match config_block(block) {
            Some(contents) => {
                if contents.len() as u32 != size {
                    eprintln!(
                        "cfg: GetConfig block {block:#010X}: title asked {size} bytes, template is {}",
                        contents.len()
                    );
                }
                let wanted = data.len().min(contents.len());
                data[..wanted].copy_from_slice(&contents[..wanted]);
            }
            None => eprintln!(
                "cfg: GetConfig block {block:#010X} size {size}: not modelled, answering zeros"
            ),
        }
        memory.write(buffer.pc, address, &data);
        buffer.reply_mapped(memory, 0x0001, descriptor, address);
    }

    /// gsp::Gpu 0x0013: the interrupt relay. The title hands over the event it wants the GPU
    /// to signal once per frame; the handle sits in word 2, not behind a descriptor.
    ///
    /// The reply is the one the real GSP sends: the client thread's index and, in the
    /// translate section, the handle of the shared block it will map for the interrupt queue
    /// and the command ring. A host that answers with nothing leaves the previous reply's
    /// translate word in place, and the client maps whatever handle was there (the boot's
    /// first take was the `hid:USER` session).
    fn gsp_register_interrupt(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        // 0x00130042: one normal word, then the interrupt event in the handle slot. The
        // word at 2 is the descriptor, which reads 0 here, so the handle itself is at 3.
        let handle = buffer.get(memory, 3);
        if !matches!(self.get(handle), Some(Object::Event { .. })) {
            eprintln!("gsp::Gpu 0x0013: handle {handle:#06X} is not an event this kernel made");
        }
        self.gsp.interrupt = Some(handle);
        self.gsp.next_frame = Some(self.ticks + self.display_ticks);
        let block = match self.gsp.block {
            Some(block) => block,
            None => {
                let block = self.create(Object::MemoryBlock {
                    size: GSP_BLOCK_SIZE,
                    mapped: Some(GSP_SHARED_MEMORY),
                });
                self.gsp.block = Some(block);
                block
            }
        };
        buffer.set(memory, 0, CommandBuffer::header(0x0013, 2, 2));
        // 0x2A07 tells the caller the GPU was already up, so it skips its own first setup;
        // the real GSP answers every registration with it (zakuro's gsp.rs does the same)
        buffer.set(memory, 1, 0x2A07);
        buffer.set(memory, 2, 0); // client thread index: the host serves one client
        buffer.set(memory, 3, 0x0200_0000);
        buffer.set(memory, 4, block);
    }

    /// gsp::Gpu 0x0018 ImportDisplayCaptureInfo: what each LCD controller is scanning out
    /// right now, left then right address, format and stride per screen, as eight words.
    /// The photo save captures a frame through this; an empty reply leaves the caller with
    /// no source addresses, and the display transfer it builds from them reads nothing.
    fn gsp_import_display_capture_info(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let info = self.gpu.display_capture_info();
        buffer.reply(memory, 0x0018, &info);
    }

    /// gsp::Gpu 0x0001/0x0002: register writes, the second one masked (the new value's set
    /// bits OR'ed into what the register already holds' cleared bits). The registers live in
    /// the GPU, not in guest memory; a burst the real GSP would refuse is counted and dropped
    fn gsp_write_registers(
        &mut self,
        buffer: &CommandBuffer,
        memory: &mut Memory,
        command: u16,
        masked: bool,
    ) {
        let offset = buffer.get(memory, 1);
        let size = buffer.get(memory, 2);
        let source = buffer.get(memory, 4);
        let mask = if masked {
            Some(buffer.get(memory, 6))
        } else {
            None
        };
        if std::env::var_os("MIRAI_GX").is_some() {
            // a register written straight from the guest instead of through a command list
            let value = if size >= 4 {
                u32::from_le_bytes(memory.peek(source, 4).try_into().unwrap())
            } else {
                0
            };
            eprintln!("regs offset={offset:#06X} size={size} source={source:#010X} value={value:#010X} mask={mask:08X?}");
        }
        self.gpu.write_registers(memory, offset, size, source, mask);
        buffer.reply(memory, command, &[]);
    }

    /// gsp::Gpu 0x0003: the same register written once per word, how a command's data reaches
    /// the GPU without a command list
    fn gsp_write_registers_repeat(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let offset = buffer.get(memory, 1);
        let size = buffer.get(memory, 2);
        let source = buffer.get(memory, 4);
        for i in 0..size / 4 {
            let value = memory.read_u32(0, source + i * 4);
            self.gpu.write_external(offset, value);
        }
        buffer.reply(memory, 0x0003, &[]);
    }

    fn gsp_read_registers(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let offset = buffer.get(memory, 1);
        let size = buffer.get(memory, 2);
        let destination = buffer.get(memory, 4);
        self.gpu.read_registers(memory, offset, size, destination);
        buffer.reply(memory, 0x0004, &[]);
    }

    /// gsp::Gpu 0x0005: which buffer each screen scans out. The first frame's addresses show
    /// where the title's drawing landed, so a reader can find it
    fn gsp_set_buffer_swap(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let screen = buffer.get(memory, 1);
        let active = buffer.get(memory, 2);
        let left = buffer.get(memory, 3);
        let right = buffer.get(memory, 4);
        let stride = buffer.get(memory, 5);
        let format = buffer.get(memory, 6);
        self.gpu
            .set_framebuffer(screen, active, left, right, stride, format);
        if self.gpu.buffer_swaps <= 4 {
            eprintln!(
                "gsp::Gpu SetBufferSwap: screen {screen} active {active} left {left:#010X} right {right:#010X} stride {stride:#X} format {format:#X}"
            );
        }
        buffer.reply(memory, 0x0005, &[]);
    }

    /// gsp::Gpu 0x0006: a command list submitted straight from the calling thread, no ring
    fn gsp_set_command_list(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let address = buffer.get(memory, 1) & !7;
        let size = buffer.get(memory, 2) & !3;
        self.gpu.submit_command_list(memory, address, size);
        self.relay_interrupt(memory, crate::gpu::INTERRUPT_P3D);
        buffer.reply(memory, 0x0006, &[]);
    }

    /// gsp::Gpu 0x0007: a plain byte copy between buffers the GPU can see
    fn gsp_request_dma(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let source = buffer.get(memory, 1);
        let destination = buffer.get(memory, 2);
        let size = buffer.get(memory, 3);
        let data = memory.peek(source, size as usize);
        memory.write(0, destination, &data);
        self.relay_interrupt(memory, crate::gpu::INTERRUPT_DMA);
        buffer.reply(memory, 0x0007, &[]);
    }

    /// gsp::Gpu 0x000C: run whatever the client queued in the GSP shared block. The ring's
    /// control word says where the reader is and how many entries wait; the reader moves it
    /// before a command runs, so a command that reenters here sees the ring as it is
    fn gsp_trigger_queue(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let ring = GSP_SHARED_MEMORY + crate::gpu::COMMAND_RING_BASE;
        let mut ran = 0u32;
        while let Some(entry) = crate::gpu::next_ring_entry(memory, ring) {
            if self.profile {
                let started = std::time::Instant::now();
                let label = format!("{:?}", entry.command);
                self.gx_command(memory, entry);
                *self
                    .profile_gx
                    .entry(label)
                    .or_insert(std::time::Duration::ZERO) += started.elapsed();
            } else {
                self.gx_command(memory, entry);
            }
            ran += 1;
            if ran >= 0x100 {
                eprintln!("gsp::Gpu: the command ring still holds entries after {ran} commands");
                break;
            }
        }
        buffer.reply(memory, 0x000C, &[]);
    }

    /// one GX command off the ring. The GPU does the work and an interrupt says which part
    /// finished: a title waits on those events, so a command that runs silently leaves the
    /// next frame queued behind it
    fn gx_command(&mut self, memory: &mut Memory, entry: crate::gpu::RingEntry) {
        use crate::gpu::{
            GxCommand, INTERRUPT_DMA, INTERRUPT_P3D, INTERRUPT_PPF, INTERRUPT_PSC0, INTERRUPT_PSC1,
        };
        let data = entry.data;
        if std::env::var_os("MIRAI_GX").is_some() {
            // the addresses a title puts in its command stream are the ground truth for which
            // window the GPU should touch: physical VRAM, a heap, a framebuffer
            eprintln!("gx {:?}: {:08X?}", entry.command, &data[..6]);
        }
        match entry.command {
            GxCommand::RequestDma => {
                let copied = memory.peek(data[0], data[2] as usize);
                memory.write(0, data[1], &copied);
                self.relay_interrupt(memory, INTERRUPT_DMA);
            }
            GxCommand::ProcessCommandList => {
                self.gpu
                    .submit_command_list(memory, data[0] & !7, data[1] & !3);
                self.relay_interrupt(memory, INTERRUPT_P3D);
            }
            GxCommand::MemoryFill => {
                for bank in 0..2u32 {
                    let start = data[(bank * 3) as usize];
                    let value = data[(bank * 3 + 1) as usize];
                    let end = data[(bank * 3 + 2) as usize];
                    if start == 0 || end <= start {
                        continue;
                    }
                    let width = fill_width(data[6] >> (bank * 16));
                    self.gpu.memory_fill(memory, start, end, value, width);
                    self.relay_interrupt(
                        memory,
                        if bank == 0 {
                            INTERRUPT_PSC0
                        } else {
                            INTERRUPT_PSC1
                        },
                    );
                }
            }
            GxCommand::DisplayTransfer => {
                if std::env::var_os("MIRAI_TRANSFERS").is_some() {
                    // the command's own words: the field order below is an assumption, and a
                    // transfer that reads the wrong buffer looks exactly like a picture that
                    // never arrives
                    let mut raw = String::new();
                    for word in data.iter().take(7) {
                        raw.push_str(&format!("{word:08X} "));
                    }
                    eprintln!("transfer words [{raw}]");
                }
                self.gpu
                    .display_transfer(memory, data[0], data[1], data[2], data[3], data[4]);
                self.relay_interrupt(memory, INTERRUPT_PPF);
            }
            GxCommand::TextureCopy => {
                self.gpu
                    .texture_copy(memory, data[0], data[1], data[2], data[3], data[4]);
                self.relay_interrupt(memory, INTERRUPT_PPF);
            }
            GxCommand::CacheFlush => {}
            GxCommand::Unknown(id) => eprintln!("gsp::Gpu: GX command {id:#04X} has no handler"),
        }
    }

    /// gsp::Gpu 0x000D: a display transfer queued by the calling thread instead of the ring
    fn gsp_display_transfer(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let input = buffer.get(memory, 1);
        let output = buffer.get(memory, 2);
        let input_dimensions = buffer.get(memory, 3);
        let output_dimensions = buffer.get(memory, 4);
        let flags = buffer.get(memory, 5);
        self.gpu.display_transfer(
            memory,
            input,
            output,
            input_dimensions,
            output_dimensions,
            flags,
        );
        self.relay_interrupt(memory, crate::gpu::INTERRUPT_PPF);
        buffer.reply(memory, 0x000D, &[]);
    }

    fn gsp_texture_copy(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let input = buffer.get(memory, 1);
        let output = buffer.get(memory, 2);
        let size = buffer.get(memory, 3);
        let input_gap = buffer.get(memory, 4);
        let output_gap = buffer.get(memory, 5);
        self.gpu
            .texture_copy(memory, input, output, size, input_gap, output_gap);
        self.relay_interrupt(memory, crate::gpu::INTERRUPT_PPF);
        buffer.reply(memory, 0x000E, &[]);
    }

    /// gsp::Gpu 0x000F: the immediate form of MemoryFill, two banks each with its own control
    fn gsp_memory_fill(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        if std::env::var_os("MIRAI_GPU_FILL").is_some() {
            // the command's own words: the parsed range above is only as good as the guess about
            // which word is which, and a clear that lands on the wrong buffer is exactly what a
            // wrong guess looks like
            let mut raw = String::new();
            for index in 1..=8 {
                raw.push_str(&format!("{:08X} ", buffer.get(memory, index)));
            }
            eprintln!("fill words [{raw}]");
        }
        for bank in 0..2u32 {
            let start = buffer.get(memory, 1 + bank * 3);
            let value = buffer.get(memory, 2 + bank * 3);
            let end = buffer.get(memory, 3 + bank * 3);
            if start == 0 || end <= start {
                continue;
            }
            let width = fill_width(buffer.get(memory, 7 + bank));
            self.gpu.memory_fill(memory, start, end, value, width);
            self.relay_interrupt(
                memory,
                if bank == 0 {
                    crate::gpu::INTERRUPT_PSC0
                } else {
                    crate::gpu::INTERRUPT_PSC1
                },
            );
        }
        buffer.reply(memory, 0x000F, &[]);
    }

    /// hid:USER 0x000A GetIPCHandles: the handles the HID layer runs on — the shared memory
    /// block it maps for the input state and the two events it waits on. The client maps the
    /// block itself at an address of its choosing (the boot's first frame needs HID up), so
    /// the block has to be a real `MemoryBlock` this kernel can map, and the handles have to
    /// sit in the translate section where the client's decoder reads them
    /// cam:u, the stereo camera AR mode opens. There is no picture to deliver here, but the
    /// events the client waits on must arrive: an empty successful reply leaves it with
    /// handle 0, and it then waits on that forever. Every handle request gets a real event
    /// that `frame` signals once a frame; the other commands answer in the shape libctru
    /// reads so the mode can reach its screen and be left again.
    fn camera_request(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let command = buffer.command(memory);
        if std::env::var_os("MIRAI_CAMERA").is_some() {
            let mut raw = String::new();
            for index in 1..=6 {
                raw.push_str(&format!("{:08X} ", buffer.get(memory, index)));
            }
            eprintln!("cam: {command:#06X} at frame {} [{raw}]", self.frames);
        }
        match command {
            // Activate(0) turns the cameras off. The capture thread is parked on one of the
            // vsync/receive events when the title leaves AR mode and closes their handles
            // right after this call; waking the pending events here lets it run its stop
            // path instead of staying parked on events nobody will signal again.
            0x0013 => {
                if buffer.get(memory, 1) == 0 {
                    self.signal_camera_events();
                }
                buffer.reply(memory, command, &[]);
            }
            // DriverInitialize / DriverFinalize start and end a camera session. A finalize
            // drops the events it still tracks: their handles are free to be reused.
            0x0039 => {
                self.camera_events.clear();
                buffer.reply(memory, command, &[]);
            }
            0x003A => {
                self.camera_events.clear();
                buffer.reply(memory, command, &[]);
            }
            // GetVsyncInterruptEvent / SetReceiving: each hands the client an event that
            // is signalled once a frame (the camera ticking and a frame having landed).
            0x0005 | 0x0007 => {
                let event = self.create(Object::Event { signaled: false });
                self.camera_events.push(event);
                buffer.reply_with_handle(memory, command, event);
            }
            // GetBufferErrorInterruptEvent: the handle is real, but it is never signalled.
            // The camera never reports a buffer error, and signalling this event would make
            // a title take its error path every frame.
            0x0006 => {
                let event = self.create(Object::Event { signaled: false });
                buffer.reply_with_handle(memory, command, event);
            }
            // GetMaxBytes: the largest transfer, in bytes, that divides a frame of the
            // given size and fits in one camera transfer (2560 bytes, steps of 256).
            0x000D => {
                let width = buffer.get(memory, 1);
                let height = buffer.get(memory, 2);
                match Self::camera_max_bytes(width, height) {
                    Some(bytes) => buffer.reply(memory, command, &[bytes]),
                    None => buffer.fail(memory, command, 0xE0E0_1BFD),
                }
            }
            // GetMaxLines: the largest number of lines a transfer can cover for the size.
            0x000A => {
                let width = buffer.get(memory, 1);
                let height = buffer.get(memory, 2);
                match Self::camera_max_lines(width, height) {
                    Some(lines) => buffer.reply(memory, command, &[lines]),
                    None => buffer.fail(memory, command, 0xE0E0_1BFD),
                }
            }
            // IsFinishedReceiving: the frame is taken as soon as it was asked for.
            0x0008 => buffer.reply(memory, command, &[1]),
            // IsBusy: never busy; IsTrimming: trimming is off; the getters that follow are
            // the zero values of the state the setters set.
            0x0003 | 0x000F => buffer.reply(memory, command, &[0]),
            0x0011 => buffer.reply(memory, command, &[0; 5]),
            // GetStereoCameraCalibrationData: a console's real stereo calibration. A title
            // that gets invalid data here divides by zero and spins in a float modulo loop.
            0x002B => buffer.reply(memory, command, &Self::stereo_calibration()),
            // The remaining setters and actions (SetReceiving's parameters, start/stop,
            // trimming, activation, brightness and vsync synchronisation) have nothing to
            // do without a camera, and success is all the client checks.
            _ => buffer.reply(memory, command, &[]),
        }
    }

    fn signal_camera_events(&mut self) {
        for index in 0..self.camera_events.len() {
            let handle = self.camera_events[index];
            if let Some(Object::Event { signaled }) = self.get_mut(handle) {
                *signaled = true;
            }
        }
    }

    /// The largest transfer, in bytes, for a frame of the given size: a multiple of 256
    /// that divides the frame and is at most 2560, the camera's limit. `None` when the
    /// frame size is not a whole number of 256-byte units.
    fn camera_max_bytes(width: u32, height: u32) -> Option<u32> {
        const UNIT: u32 = 256;
        const MOST: u32 = 2560;
        let frame = width.checked_mul(height)?.checked_mul(2)?;
        if width == 0 || height == 0 || !frame.is_multiple_of(UNIT) {
            return None;
        }
        let mut bytes = MOST;
        while !frame.is_multiple_of(bytes) {
            bytes -= UNIT;
        }
        Some(bytes)
    }

    /// The largest number of lines a transfer can cover: at most 2560 bytes of rows,
    /// dividing the height, and a whole number of 256-byte units.
    fn camera_max_lines(width: u32, height: u32) -> Option<u32> {
        const UNIT: u32 = 256;
        const MOST: u32 = 2560;
        let frame = width.checked_mul(height)?.checked_mul(2)?;
        if width == 0 || height == 0 || !frame.is_multiple_of(UNIT) {
            return None;
        }
        let mut lines = (MOST / width).min(height);
        while lines > 0
            && (!height.is_multiple_of(lines) || !(lines * width * 2).is_multiple_of(UNIT))
        {
            lines -= 1;
        }
        (lines > 0).then_some(lines)
    }

    /// A console's stereo camera calibration, from Azahar's and Zakuro's camera service:
    /// the angle and distance between the two outer cameras. Invalid data (all zeroes)
    /// leaves AR mode spinning in a float modulo loop instead of drawing.
    fn stereo_calibration() -> [u32; 16] {
        let float = |value: f32| value.to_bits();
        [
            0, // the XY rotation is not valid, and three reserved bytes
            float(1.0),
            float(0.0),
            float(-35.0),
            float(0.0),
            float(0.0),
            float(0.0),
            float(64.0),
            float(64.0),
            float(250.0),
            float(35.0),
            640 | 480 << 16,
            0,
            0,
            0,
            0,
        ]
    }

    /// y2r:u, the colour converter the video player drives. It holds the picture's shape and
    /// the plane addresses, converts on StartConversion, and signals the transfer-end event
    /// the title waits on. Every command answers: a player refused here gives up before it
    /// ever opens its movie, which is how this service went unnoticed for so long.
    fn y2r_request(&mut self, buffer: &CommandBuffer, memory: &mut Memory, ctx: &mut Context) {
        let command = buffer.command(memory);
        let probe = std::env::var_os("MIRAI_Y2R").is_some();
        if probe {
            let mut raw = String::new();
            for index in 1..=8 {
                raw.push_str(&format!("{:08X} ", buffer.get(memory, index)));
            }
            eprintln!("y2r: {command:#06X} at frame {} [{raw}]", self.frames);
        }
        match command {
            // SetInputFormat / SetOutputFormat / SetRotation / SetBlockAlignment
            0x0001 => self.y2r.input_format = buffer.get(memory, 1) as u8,
            0x0003 => self.y2r.output_format = buffer.get(memory, 1) as u8,
            0x0005 => self.y2r.rotation = buffer.get(memory, 1) as u8,
            0x0007 => self.y2r.block_alignment = buffer.get(memory, 1) as u8,
            // the paired Get* commands, one value each
            0x0002 => return buffer.reply(memory, command, &[self.y2r.input_format as u32]),
            0x0004 => return buffer.reply(memory, command, &[self.y2r.output_format as u32]),
            0x0006 => return buffer.reply(memory, command, &[self.y2r.rotation as u32]),
            0x0008 => return buffer.reply(memory, command, &[self.y2r.block_alignment as u32]),
            // SetTransferEndInterrupt / GetTransferEndInterrupt
            0x000D => self.y2r.transfer_end_interrupt = buffer.get(memory, 1) & 1 != 0,
            0x000E => {
                return buffer.reply(memory, command, &[self.y2r.transfer_end_interrupt as u32])
            }
            // GetTransferEndEvent: the handle a player waits on, so a conversion must signal it
            0x000F => {
                let event = match self.y2r.event {
                    Some(event) => event,
                    None => {
                        let event = self.create(Object::Event { signaled: false });
                        self.y2r.event = Some(event);
                        event
                    }
                };
                return buffer.reply_with_handle(memory, command, event);
            }
            // SetSendingY / SetSendingU / SetSendingV / SetSendingYuv / SetReceiving
            0x0010 => self.y2r.sending_y = Self::y2r_plane(buffer, memory),
            0x0011 => self.y2r.sending_u = Self::y2r_plane(buffer, memory),
            0x0012 => self.y2r.sending_v = Self::y2r_plane(buffer, memory),
            0x0013 => self.y2r.sending_yuv = Self::y2r_plane(buffer, memory),
            0x0018 => self.y2r.receiving = Self::y2r_plane(buffer, memory),
            // IsFinishedSendingYuv/Y/U/V and IsFinishedReceiving: a conversion is synchronous
            // here, so everything it was asked to take and give is already done
            0x0014 | 0x0015 | 0x0016 | 0x0017 | 0x0019 => {
                return buffer.reply(memory, command, &[1])
            }
            // SetInputLineWidth / GetInputLineWidth
            0x001A => self.y2r.input_line_width = buffer.get(memory, 1) as u16,
            0x001B => return buffer.reply(memory, command, &[self.y2r.input_line_width as u32]),
            // SetInputLines / GetInputLines
            0x001C => self.y2r.input_lines = buffer.get(memory, 1) as u16,
            0x001D => return buffer.reply(memory, command, &[self.y2r.input_lines as u32]),
            // SetCoefficientParams / GetCoefficientParams: sixteen bit fixed point, negatives and all
            0x001E => {
                for (slot, coefficient) in self.y2r.coefficients.iter_mut().enumerate() {
                    let pair = buffer.get(memory, 1 + slot as u32 / 2);
                    let half = (pair >> ((slot as u32 % 2) * 16)) & 0xFFFF;
                    *coefficient = half as i16;
                }
            }
            0x001F => {
                let mut words = [0u32; 4];
                for (slot, word) in words.iter_mut().enumerate() {
                    let pair = (
                        self.y2r.coefficients[slot * 2] as u16 as u32,
                        self.y2r.coefficients[slot * 2 + 1] as u16 as u32,
                    );
                    *word = pair.0 | (pair.1 << 16);
                }
                return buffer.reply(memory, command, &words);
            }
            // SetStandardCoefficient / GetStandardCoefficientParams
            0x0020 => self.y2r.use_standard(buffer.get(memory, 1) as u8),
            0x0021 => {
                return buffer.reply(memory, command, &[self.y2r.standard_coefficient as u32])
            }
            // SetAlpha / GetAlpha
            0x0022 => self.y2r.alpha = buffer.get(memory, 1) as u16,
            0x0023 => return buffer.reply(memory, command, &[self.y2r.alpha as u32]),
            // StartConversion: the pixels land in the receiving buffer before the reply
            0x0026 => {
                let pixels = self.y2r.convert(ctx.r[15], memory);
                if probe {
                    eprintln!(
                        "y2r: converted {pixels} pixels, last {:?}, in {}x{} format {} wide {}, out format {} block {}, rotation {}, receiving {:?}",
                        self.y2r.last,
                        self.y2r.input_line_width,
                        self.y2r.input_lines,
                        self.y2r.input_format,
                        self.y2r.input_format == 2 || self.y2r.input_format == 3,
                        self.y2r.output_format,
                        self.y2r.block_alignment,
                        self.y2r.rotation,
                        self.y2r.receiving,
                    );
                }
                if self.y2r.transfer_end_interrupt {
                    if let Some(event) = self.y2r.event {
                        if let Some(Object::Event { signaled }) = self.get_mut(event) {
                            *signaled = true;
                        }
                    }
                }
            }
            // StopConversion has nothing to cancel; IsBusyConversion is never busy
            0x0027 => {}
            0x0028 => return buffer.reply(memory, command, &[0]),
            // SetPackageParameter: formats and line sizes in three words, as the service's own
            // PackageParameter struct lays them out
            0x0029 => self.y2r_set_package(buffer, memory),
            // GetPackageParameter answers with the same three words
            0x002D => {
                self.y2r_get_package(buffer, memory);
                return;
            }
            // PingProcess: one driver is connected
            0x002A => return buffer.reply(memory, command, &[1]),
            // DriverInitialize / DriverFinalize
            _ => {}
        }
        buffer.reply(memory, command, &[]);
    }

    /// y2r:u SetPackageParameter: u8 input format, u8 output format, u8 rotation, u8 block
    /// alignment, s16 line width, s16 lines, u8 standard, u8 padding, s16 alpha
    fn y2r_set_package(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let words = [
            buffer.get(memory, 1),
            buffer.get(memory, 2),
            buffer.get(memory, 3),
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        if bytes.len() < 12 {
            return;
        }
        self.y2r.input_format = bytes[0];
        self.y2r.output_format = bytes[1];
        self.y2r.rotation = bytes[2];
        self.y2r.block_alignment = bytes[3];
        self.y2r.input_line_width = u16::from_le_bytes([bytes[4], bytes[5]]);
        self.y2r.input_lines = u16::from_le_bytes([bytes[6], bytes[7]]);
        self.y2r.standard_coefficient = bytes[8];
        self.y2r.alpha = u16::from_le_bytes([bytes[10], bytes[11]]);
    }

    fn y2r_get_package(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let mut bytes = [0u8; 12];
        bytes[0] = self.y2r.input_format;
        bytes[1] = self.y2r.output_format;
        bytes[2] = self.y2r.rotation;
        bytes[3] = self.y2r.block_alignment;
        bytes[4..6].copy_from_slice(&self.y2r.input_line_width.to_le_bytes());
        bytes[6..8].copy_from_slice(&self.y2r.input_lines.to_le_bytes());
        bytes[8] = self.y2r.standard_coefficient;
        bytes[10..12].copy_from_slice(&self.y2r.alpha.to_le_bytes());
        let words: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk))
            .collect();
        buffer.reply(memory, 0x002D, &words);
    }

    /// A plane request names its buffer in the first words of its command: the buffer's
    /// address, then its size in bytes. This title has two plane forms —
    /// `SetSendingY  20F2CE00 00017700 00000190 00000070` and
    /// `SetReceiving 20F5A080 00046500 00002580 00000A80`.
    ///
    /// The address is the word that lands in memory this process can reach; a size and a
    /// line width are plain numbers and land nowhere. That test matters because the video
    /// buffers sit in the GSP heap at 0x20xxxxxx, above the range an earlier bound allowed,
    /// which made the size (0x46500) come back as the address and sent every converted frame
    /// into unmapped memory.
    fn y2r_plane(buffer: &CommandBuffer, memory: &mut Memory) -> Option<(u32, u32, u32, u32)> {
        for index in 1..=5 {
            let value = buffer.get(memory, index);
            if value != 0 && memory.region_at(value).is_some() {
                // [address, image size, transfer unit, gap]: the last two are the plane's stride,
                // and a plane read without them comes out as noise (see y2r::receive)
                return Some((
                    value,
                    buffer.get(memory, index + 1),
                    buffer.get(memory, index + 2),
                    buffer.get(memory, index + 3),
                ));
            }
        }
        None
    }

    fn begin_hid(&mut self) {
        let end = self.ticks;
        if self.hid_next > end {
            return;
        }
        let period = if self.hid_tick_frames {
            FRAME_TICKS
        } else {
            (268_111_856 / self.hid_hz).max(1)
        };
        // Keep the original clock: write at most one lap; after a large clock jump, restart
        // timing from the current instant. Changing the starting phase would change which
        // historic frames wrap, affecting touch lookback.
        let first = self.hid_next;
        let last = first + ((end - first) / period).min(7) * period;
        self.hid_next = if end - last >= period {
            end.saturating_add(period)
        } else {
            last.saturating_add(period)
        };
        self.hid_pending = Some(HidBatch {
            first,
            last,
            period,
        });
        if self.hid_address.is_some() {
            for i in 0..self.hid_events.len() {
                let handle = self.hid_events[i];
                if let Some(Object::Event { signaled }) = self.get_mut(handle) {
                    *signaled = true;
                }
            }
        }
    }

    pub fn hid_batch(&self) -> Option<HidBatch> {
        self.hid_pending
    }

    /// Write once per boundary, without adding samples or rewriting history the game has already
    /// read. When event timing collapses several pad transitions onto one sample point, keep each
    /// distinct transition as its own entry so a short chord is not overwritten by its release.
    pub fn publish_hid(&mut self, memory: &mut Memory) {
        let Some(batch) = self.hid_pending.take() else {
            return;
        };
        let mut pad = 0;
        let mut touch = 0;
        for i in 0..=(batch.last - batch.first) / batch.period {
            let at = batch.first + i * batch.period;
            let sample_ticks = if self.hid_tick_frames {
                self.frames * FRAME_TICKS
            } else {
                at
            };
            let mut changed = false;
            while let Some(&(tick, mask)) = self.hid_pad_events.get(pad) {
                if tick > at {
                    break;
                }
                pad += 1;
                if mask == self.hid_pad {
                    continue;
                }
                // A later transition would overwrite this one. The regular sample
                // below publishes the final state along with touch and motion.
                if changed {
                    self.hid_write_pad(memory, sample_ticks);
                }
                self.hid_pad = mask;
                changed = true;
            }
            while let Some(&(tick, point)) = self.hid_touch_events.get(touch) {
                if tick > at {
                    break;
                }
                self.hid_touch = point;
                touch += 1;
            }
            self.hid_update_at(memory, at);
        }
        self.hid_pad_events.drain(..pad);
        self.hid_touch_events.drain(..touch);
    }

    /// Write the pad and touch entries and move each history's index. The headers carry
    /// the sample's own time, not the frame's. Offsets come from the
    /// block's layout — `0x00` pad header, `0x28` eight 16-byte pad entries, `0xA8` touch
    /// header, `0xC8` eight 8-byte touch entries (`x`, `y`, `valid`).
    fn hid_update_at(&mut self, memory: &mut Memory, ticks: u64) {
        if self.hid_address.is_none() {
            return;
        }
        // a scripted touch lands on the frame it names, so a headless run can press and let
        // go at moments a human would have picked by hand
        while self.hid_script_at < self.hid_script.len()
            && self.hid_script[self.hid_script_at].0 <= self.frames
        {
            self.hid_touch = self.hid_script[self.hid_script_at].1;
            self.hid_script_at += 1;
        }
        // a scripted button lands on the frame it names, the same way a touch does
        while self.hid_pad_script_at < self.hid_pad_script.len()
            && self.hid_pad_script[self.hid_pad_script_at].0 <= self.frames
        {
            self.hid_pad = self.hid_pad_script[self.hid_pad_script_at].1;
            self.hid_pad_script_at += 1;
        }
        let ticks = if self.hid_tick_frames {
            self.frames * FRAME_TICKS
        } else {
            ticks
        };
        // The room shutter is L+R or the camera icon in the top-left corner.
        if self.hid_pad & 0x300 == 0x300 || matches!(self.hid_touch, Some((0..=43, 0..=22))) {
            self.gpu.arm_photo_capture();
        }
        self.hid_write_pad(memory, ticks);
        let base = self.hid_address.expect("the pad block was just checked");
        // touch: the position while the screen is held, and the place it was let go of while
        // it is not. A release is a sample of its own on the console, and the title reads it to
        // decide which button a tap belonged to, so the last position has to outlive the press
        if let Some((x, y)) = self.hid_touch {
            self.hid_touch_last = (x, y);
        }
        let (x, y, valid) = match self.hid_touch {
            Some((x, y)) => (x, y, 1),
            None => (self.hid_touch_last.0, self.hid_touch_last.1, 0),
        };
        self.hid_touch_index = (self.hid_touch_index + 1) % 8;
        let touch_entry = base + 0xC8 + self.hid_touch_index * 8;
        memory.write_u32(0, base + 0xB8, self.hid_touch_index);
        memory.write_u32(0, base + 0xC0, x as u32 | ((y as u32) << 16));
        memory.write_u32(0, base + 0xC4, valid);
        memory.write_u32(0, touch_entry, x as u32 | ((y as u32) << 16));
        memory.write_u32(0, touch_entry + 4, valid);
        if self.hid_touch_index == 0 {
            let old = memory.read_u32(0, base + 0xA8) as u64
                | ((memory.read_u32(0, base + 0xAC) as u64) << 32);
            memory.write_u32(0, base + 0xB0, old as u32);
            memory.write_u32(0, base + 0xB4, (old >> 32) as u32);
            memory.write_u32(0, base + 0xA8, ticks as u32);
            memory.write_u32(0, base + 0xAC, (ticks >> 32) as u32);
        }
        // the motion sensors' rings, when a gamepad reports them
        if let Some((accel, gyro)) = self.hid_motion {
            self.hid_accel_index = (self.hid_accel_index + 1) % 8;
            self.hid_gyro_index = (self.hid_gyro_index + 1) % 32;
            write_motion(memory, base + 0x108, ticks, self.hid_accel_index, accel);
            write_motion(memory, base + 0x158, ticks, self.hid_gyro_index, gyro);
        }
    }

    /// Append one pad sample to its history without touching the touch or motion rings. The
    /// caller advances time for the frame's final sample through [`Self::hid_update_at`].
    fn hid_write_pad(&mut self, memory: &mut Memory, ticks: u64) {
        let Some(base) = self.hid_address else { return };
        // pad: the buttons the host holds down, as the console reports them. The entry has to
        // be written every frame, because an index that never moves is a state the title
        // never sees change. The touch does not belong here: Azahar masks the reported keys
        // with `HID_VALID_KEYS = 0xF0003FFF` (hid.cpp:153), and bit 20 — its
        // `LIBCTRU_TOUCH_KEY` — is outside that mask, so the console never reports a touch
        // through the pad state. A host that puts it there tells the title something no
        // console would.
        // a console's input module adds the stick's direction to the pad word as four bits:
        // a title reading directions, rather than the raw position in the history, saw a
        // stick that never turned while these were left out
        let state = self.hid_pad | circle_pad_bits(self.hid_circle);
        let old_state = self.hid_pad_state;
        let changed = state ^ old_state;
        self.hid_pad_state = state;
        // the entry still has to be written every frame, because an index that never moves is
        // a state the title never sees change
        self.hid_pad_index = (self.hid_pad_index + 1) % 8;
        let pad_entry = base + 0x28 + self.hid_pad_index * 16;
        memory.write_u32(0, base + 0x10, self.hid_pad_index);
        memory.write_u32(0, base + 0x1C, state);
        memory.write_u32(0, pad_entry, state);
        memory.write_u32(0, pad_entry + 4, changed & state);
        memory.write_u32(0, pad_entry + 8, changed & old_state);
        let (circle_x, circle_y) = self.hid_circle;
        memory.write_u32(
            0,
            pad_entry + 12,
            (circle_x as u16 as u32) | ((circle_y as u16 as u32) << 16),
        );
        if self.hid_stick_centred || self.hid_circle_active {
            // the 3D slider is off and the analog stick is where the gamepad holds it: a
            // console reports both, and a title that reads the whole header can tell
            // "centred" from "field never written"
            let x = ((circle_x as i32 + 150) * 255 / 300).clamp(0, 255) as u32;
            let y = ((circle_y as i32 + 150) * 255 / 300).clamp(0, 255) as u32;
            memory.write_u32(0, base + 0x18, 0);
            memory.write_u32(0, base + 0x20, x | (y << 8));
        }
        if self.hid_pad_index == 0 {
            let old =
                memory.read_u32(0, base) as u64 | ((memory.read_u32(0, base + 4) as u64) << 32);
            memory.write_u32(0, base + 8, old as u32);
            memory.write_u32(0, base + 12, (old >> 32) as u32);
            memory.write_u32(0, base, ticks as u32);
            memory.write_u32(0, base + 4, (ticks >> 32) as u32);
        }
    }

    /// What the host puts on the touchscreen now: a script's picture of the screen, which
    /// holds until the next call. `None` is "the screen is not being touched", which is a
    /// real state the block has to carry, not an absence of news. The window's own edges go
    /// through [`Self::set_touch_events`] instead, so both of a tap's edges survive one frame.
    pub fn set_touch(&mut self, touch: Option<(u16, u16)>) {
        self.hid_touch = touch;
    }

    /// Touch edges fall on this frame's not-yet-published sample points.
    pub fn set_touch_events(&mut self, events: &[(u64, Option<(u16, u16)>)]) {
        self.hid_touch_events.extend_from_slice(events);
    }

    /// Forgets the queued touch edges: a script owns the screen, and an edge the window left
    /// behind must not land after it.
    pub fn clear_touch_events(&mut self) {
        self.hid_touch_events.clear();
    }

    /// Hands the kernel the gamepad's button edges the window saw since the last frame, each
    /// with the whole pad mask at that moment. The history then carries one entry per state
    /// a button went through, instead of only the state the frame's end was polled at.
    pub fn set_pad_events(&mut self, events: &[(u64, u32)]) {
        self.hid_pad_events.extend_from_slice(events);
    }

    /// The buttons the host holds down, as the console's HID bit numbers (A is bit 0). A
    /// title with a touch menu usually answers the pad too, so a menu is driven with the pad
    /// when guessing what a touch coordinate means is the slow part.
    pub fn set_pad(&mut self, pad: u32) {
        self.hid_pad_events.clear();
        self.hid_pad = pad;
    }

    /// The circle pad, in the console's ±150 units. `(0, 0)` is the stick at rest.
    pub fn set_circle_pad(&mut self, x: i16, y: i16) {
        self.hid_circle = (x.clamp(-150, 150), y.clamp(-150, 150));
        self.hid_circle_active = true;
    }

    /// The accelerometer and gyroscope, in the console's units: 512 for one g, 14.375 for one
    /// degree a second.
    pub fn set_motion(&mut self, acceleration: [i16; 3], rate: [i16; 3]) {
        self.hid_motion = Some((acceleration, rate));
    }

    /// No gamepad reports motion: the last sample must not stay in the block as if it were
    /// still the console's tilt.
    pub fn clear_motion(&mut self) {
        self.hid_motion = None;
    }

    fn hid_get_ipc_handles(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let block = match self.hid_block {
            Some(block) => block,
            None => {
                let block = self.create(Object::MemoryBlock {
                    size: HID_BLOCK_SIZE,
                    mapped: None,
                });
                self.hid_block = Some(block);
                block
            }
        };
        while self.hid_events.len() < 5 {
            let event = self.create(Object::Event { signaled: false });
            self.hid_events.push(event);
        }
        // The console answers with six handles, not three: the shared block, the two
        // pad-or-touch events, and the three the title never touches unless it asks for the
        // accelerometer, the gyroscope or the debug pad (Azahar `hid.cpp:448`
        // `PushCopyObjects(shared_mem, event_pad_or_touch_1, event_pad_or_touch_2,
        // event_accelerometer, event_gyroscope, event_debug_pad)`). A title that copies six
        // handles out of a reply carrying three reads past the end of the descriptor and
        // gives up on input altogether, which looks exactly like "nothing ever happens".
        buffer.set(memory, 0, CommandBuffer::header(0x000A, 1, 7));
        buffer.set(memory, 1, 0);
        buffer.set(memory, 2, 6 << 25); // six handles in the translate section
        buffer.set(memory, 3, block);
        buffer.set(memory, 4, self.hid_events[0]);
        buffer.set(memory, 5, self.hid_events[1]);
        buffer.set(memory, 6, self.hid_events[2]);
        buffer.set(memory, 7, self.hid_events[3]);
        buffer.set(memory, 8, self.hid_events[4]);
    }

    /// dsp::DSP GetSemaphoreEventHandle (0x0016): the event the DSP firmware signals when
    /// its semaphore moves. The audio pipeline hands this handle to a worker object and
    /// only initialises that worker when the handle is real, so an empty reply here leaves
    /// a worker whose mutex stays at zero.
    fn dsp_semaphore_event(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let event = match self.dsp_event {
            Some(event) => event,
            None => {
                let event = self.create(Object::Event { signaled: false });
                self.dsp_event = Some(event);
                event
            }
        };
        buffer.set(memory, 0, CommandBuffer::header(0x0016, 1, 2));
        buffer.set(memory, 1, 0);
        buffer.set(memory, 2, 0x0200_0000); // one handle, moving
        buffer.set(memory, 3, event);
    }

    /// dsp::DSP RegisterInterruptEvents (0x0015): the driver hands the service the event it
    /// wants raised when the firmware interrupts — word 1 picks the interrupt, word 2 the
    /// pipe, word 3 carries the handle (zero removes it). The audio path registers pipe 2
    /// and waits on that event for every audio frame, so a service that drops the handle
    /// parks the whole audio thread after its first buffer queue.
    fn dsp_register_interrupts(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let kind = buffer.get(memory, 1) as u16;
        let pipe = buffer.get(memory, 2) as u16;
        // the event sits in the fourth argument word in the retail call, while the
        // unit test and some SDK paths put it in the third; accept either
        let handle = match buffer.get(memory, 4) {
            0 => buffer.get(memory, 3),
            handle => handle,
        };
        if handle == 0 {
            self.dsp_interrupts
                .retain(|(_, registered_pipe, _)| *registered_pipe != pipe);
        } else if self.get(handle).is_some()
            && !self
                .dsp_interrupts
                .iter()
                .any(|(_, _, registered)| *registered == handle)
        {
            if std::env::var_os("MIRAI_DSP_LOG").is_some() {
                eprintln!("dsp: register interrupt {kind} on pipe {pipe}, handle {handle:#010X}");
            }
            self.dsp_interrupts.push((kind, pipe, handle));
        }
        self.start_audio_clock();
        buffer.reply(memory, 0x0015, &[]);
    }

    /// dsp::DSP SetSemaphoreMask (0x0017): which semaphore bits the driver wants reported
    /// back when the firmware signals. The value comes back as "satisfied" on every wakeup.
    fn dsp_set_semaphore_mask(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        self.dsp_mask = buffer.get(memory, 1);
        buffer.reply(memory, 0x0017, &[]);
    }

    /// dsp::DSP RecvData (0x0001): the mailbox word. The firmware's own state byte is the
    /// lowest, and a driver reads 1 when the DSP is not running.
    fn dsp_recv_data(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        buffer.reply(memory, 0x0001, &[u32::from(!self.dsp_running)]);
    }

    /// dsp::DSP ConvertProcessAddressFromDspDram (0x000C): a DSP data address, doubled and
    /// offset into the DSP RAM window the process sees. The boot converts a table of them
    /// before it ever draws, and an empty reply leaves the caller with 0.
    fn dsp_convert_address(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let address = buffer.get(memory, 1) & 0xFFFF;
        buffer.reply(memory, 0x000C, &[DSP_RAM_VADDR + (address << 1) + 0x40000]);
    }

    /// dsp::DSP LoadComponent (0x0011): the title uploads the audio firmware. The service
    /// accepts it (word 2 says so) and the firmware starts running, raising an interrupt
    /// every audio frame from then on.
    fn dsp_load_component(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        self.dsp_running = true;
        buffer.set(memory, 0, CommandBuffer::header(0x0011, 2, 2));
        buffer.set(memory, 1, 0);
        buffer.set(memory, 2, 1);
        buffer.set(memory, 3, 0x0A00_0000); // a 0-byte static buffer, the way zakuro answers
        buffer.set(memory, 4, 0);
        self.start_audio_clock();
    }

    /// dsp::DSP UnloadComponent (0x0012): the firmware stops, and with it the interrupt clock.
    fn dsp_unload_component(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        self.dsp_running = false;
        self.next_audio = None;
        buffer.reply(memory, 0x0012, &[]);
    }

    /// dsp::DSP WriteProcessPipe (0x000D): the driver pushes a command into the firmware's
    /// pipe. On the audio pipe the first byte is the firmware state change, and the firmware
    /// answers one by signalling its semaphore.
    fn dsp_write_pipe(&mut self, buffer: &CommandBuffer, memory: &mut Memory) {
        let channel = buffer.get(memory, 1);
        let size = buffer.get(memory, 2);
        let source = buffer.get(memory, 4);
        let data = memory.peek(source, size.min(0x1000) as usize);
        // pipe 2 carries the audio firmware's state: 0 = initialize, 1 = shutdown,
        // 2 = wakeup, 3 = sleep
        if channel == 2 && !data.is_empty() {
            if std::env::var_os("MIRAI_DSP_LOG").is_some() {
                eprintln!(
                    "dsp: audio pipe state {} requested, firmware {}",
                    data[0],
                    if self.dsp_running {
                        "running"
                    } else {
                        "stopped"
                    }
                );
            }
            match data[0] {
                0 => {
                    // a fresh initialize: the firmware answers with the address of every
                    // struct it exposes, how many there are first, and nothing else
                    self.dsp_running = true;
                    let mut reply = Vec::with_capacity(2 + DSP_STRUCT_ADDRESSES.len() * 2);
                    reply.extend_from_slice(&(DSP_STRUCT_ADDRESSES.len() as u16).to_le_bytes());
                    for address in DSP_STRUCT_ADDRESSES {
                        reply.extend_from_slice(&address.to_le_bytes());
                    }
                    self.dsp_pipes[2] = reply;
                }
                2 => self.dsp_running = true,
                1 | 3 => {
                    self.dsp_running = false;
                    self.next_audio = None;
                }
                _ => {}
            }
            self.signal_dsp();
            self.start_audio_clock();
        }
        buffer.reply(memory, 0x000D, &[]);
    }

    /// dsp::DSP ReadPipe / ReadPipeIfPossible (0x000E / 0x0010): hand the caller up to `size`
    /// bytes of what the firmware queued. The buffer is the request's static buffer: its
    /// descriptor and address live in the thread's IPC page at TLS+0x180, not in the command
    /// words. The caller reads the byte count out of word 2 — it walks the count it gets here,
    /// so a garbage length sends the boot round a loop converting 64 K addresses.
    fn dsp_read_pipe(
        &mut self,
        buffer: &CommandBuffer,
        memory: &mut Memory,
        command: u16,
        tls: u32,
    ) {
        let descriptor = memory.read_u32(buffer.pc, tls + 0x180);
        let destination = memory.read_u32(buffer.pc, tls + 0x184);
        let size = ((descriptor >> 14) & 0x3FFFF) as usize;
        let channel = buffer.get(memory, 1) as usize;
        let mut data = Vec::new();
        if let Some(pipe) = self.dsp_pipes.get_mut(channel) {
            let count = size.min(pipe.len());
            data.extend(pipe.drain(..count));
        }
        if destination != 0 && !data.is_empty() {
            memory.write(buffer.pc, destination, &data);
        }
        let count = data.len() as u32;
        if std::env::var_os("MIRAI_IPC").is_some() {
            eprintln!("dsp read: cmd={command:#06X} channel={channel} size={size} gave={count} at {destination:#010X} descriptor={descriptor:#010X}");
        }
        buffer.set(memory, 0, CommandBuffer::header(command, 2, 2));
        buffer.set(memory, 1, 0);
        buffer.set(memory, 2, count);
        buffer.set(memory, 3, (count << 14) | 0x2); // the static buffer it went into
        buffer.set(memory, 4, destination);
    }

    /// signals the client's interrupt event. The client blocks on the event and then drains
    /// the queue, so a relay that only queues (or only signals) leaves it half awake
    fn relay_interrupt(&mut self, memory: &mut Memory, interrupt: u8) {
        self.post_interrupt(memory, interrupt);
        if let Some(handle) = self.gsp.interrupt {
            // `MIRAI_RELAY`: the relay wakes its event by setting the flag here, not through
            // `signal_event`, so a trace hung on the signal path never sees it. Print the
            // clock the relay actually reaches, every hundred frames.
            if std::env::var_os("MIRAI_RELAY").is_some() && self.frames.is_multiple_of(100) {
                eprintln!(
                    "relay: tick={} frames={} interrupt={} handle={handle:#06X}",
                    self.ticks, self.frames, interrupt
                );
            }
            if let Some(Object::Event { signaled }) = self.get_mut(handle) {
                *signaled = true;
            }
        }
    }
}

/// The address `MIRAI_ARB_ADDR` asks to watch, and how many calls to report on it. Read once:
/// the svc handlers are per call, not per instruction, but a `getenv` per arbitrate is still
/// noise the guest does not need to pay for.
fn arb_watch() -> Option<(u32, u32)> {
    static WATCH: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *WATCH.get_or_init(|| {
        let spec = std::env::var_os("MIRAI_ARB_ADDR")?;
        let spec = spec.to_string_lossy().into_owned();
        let parse = |text: &str| u32::from_str_radix(text.trim_start_matches("0x"), 16).ok();
        match spec.split_once(':') {
            Some((address, lines)) => Some((parse(address)?, lines.parse().ok()?)),
            None => Some((parse(&spec)?, 16)),
        }
    })
}

/// `MIRAI_EVENT_TRACE=<0xHANDLE>,…`: whether one of the handles a caller named is this one,
/// so an event's whole life — created, signalled, cleared — is reported in order.
fn traced(handle: u32) -> bool {
    static WATCHED: std::sync::OnceLock<Option<Vec<u32>>> = std::sync::OnceLock::new();
    WATCHED
        .get_or_init(|| {
            let spec = std::env::var_os("MIRAI_EVENT_TRACE")?;
            let spec = spec.to_string_lossy().into_owned();
            Some(
                spec.split(',')
                    .filter_map(|one| {
                        u32::from_str_radix(one.trim().trim_start_matches("0x"), 16).ok()
                    })
                    .collect(),
            )
        })
        .as_ref()
        .is_some_and(|handles| handles.contains(&handle))
}

/// Where a timeout lands on the kernel clock. Every svc in this binary passes -1 for "wait
/// forever", which has no deadline at all.
fn deadline(ticks: u64, nanos: u64) -> Option<u64> {
    if nanos == u64::MAX {
        None
    } else {
        Some(ticks.saturating_add(nanos_to_ticks(nanos)))
    }
}

/// Nanoseconds to kernel ticks: the clock runs at 268,111,856 Hz.
fn nanos_to_ticks(nanos: u64) -> u64 {
    ((nanos as u128 * 268_111_856u128) / 1_000_000_000u128).min(u64::MAX as u128) as u64
}

/// the width a MemoryFill's control word gives: 16, 24 or 32 bits per pixel
fn fill_width(control: u32) -> u32 {
    match control & 0x300 {
        0x000 => 2,
        0x100 => 3,
        _ => 4,
    }
}

/// reads a NUL-terminated string of at most `limit` bytes from guest memory
fn read_string(memory: &mut Memory, address: u32, limit: usize) -> String {
    let bytes = memory.peek(address, limit);
    let end = bytes.iter().position(|&byte| byte == 0).unwrap_or(limit);
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// the thread's IPC command buffer is the 0x40 words at TLS+0x80, not a pointer stored there
fn command_buffer_address(tls: u32, _memory: &mut Memory, _pc: u32) -> u32 {
    tls + 0x80
}

/// The config-savegame blocks a console answers `cfg:u GetConfig` with, by block id
/// (`cfg.h:30-77`).
///
/// A title asks for one block by id and size, and the reply carries the block in the caller's
/// mapped buffer. This host used to answer "success" with nothing behind it, which looks the
/// same at the call site: the caller's buffer keeps whatever it held and only the result word
/// says anything. Block `0x00050005` is where that showed. It is the stereo camera
/// calibration, the projection divides by its screen width and multiplies by its viewing
/// distance, and the zero left in place became a NaN matrix on the first frame.
///
/// The stereo values are the ones Azahar's `cfg_defaults.cpp:31-34` lists as read from a
/// console: eye distance 62 mm, viewing distance 289 mm, panel 76.8 × 46.08 mm, then two
/// camera offsets and two more calibration lengths.
fn config_block(block: u32) -> Option<Vec<u8>> {
    Some(match block {
        // Language, 1 byte: 0 is Japanese, the language this title was made for
        0x000A_0002 => vec![0],
        // StereoCameraSettings, 8 float32
        0x0005_0005 => [62.0f32, 289.0, 76.8, 46.08, 10.0, 5.0, 55.58, 21.57]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect(),
        // SoundOutputMode, 1 byte: 1 is stereo, what a console ships with (0 mono, 2 surround)
        0x0007_0001 => vec![1],
        // RestrictedPhotoExchange, 0xC0 bytes; the firmware's default is all zeros
        0x000C_0000 => vec![0; 0xC0],
        _ => return None,
    })
}

/// A thin reader/writer over the thread's IPC command buffer.
struct CommandBuffer {
    base: u32,
    pc: u32,
}

impl CommandBuffer {
    fn get(&self, memory: &mut Memory, index: u32) -> u32 {
        memory.read_u32(self.pc, self.base + index * 4)
    }

    fn set(&self, memory: &mut Memory, index: u32, value: u32) {
        memory.write_u32(self.pc, self.base + index * 4, value);
    }

    fn command(&self, memory: &mut Memory) -> u16 {
        (self.get(memory, 0) >> 16) as u16
    }

    /// Where the request's one static buffer is, whichever way its handles were mixed in: the
    /// header says how many normal and translate words the request carries, and the buffer is
    /// the last two of the translate section (descriptor, then address).
    fn static_buffer(&self, memory: &mut Memory) -> (u32, u32) {
        let header = self.get(memory, 0);
        let normal = (header >> 6) & 0x3F;
        let translate = header & 0x3F;
        let end = 1 + normal + translate;
        if translate < 2 {
            return (0, 0);
        }
        (self.get(memory, end - 2), self.get(memory, end - 1))
    }

    /// a one-line dump of the normal parameters, for MIRAI_IPC
    fn describe(&self, memory: &mut Memory) -> String {
        let normal = (self.get(memory, 0) >> 6) & 0x3F;
        let mut out = format!("n={normal}");
        for i in 0..normal.min(12) {
            out.push_str(&format!(" p{i}={:#010X}", self.get(memory, i + 1)));
        }
        // a param that points into memory gets a peek: paths and structs show up there
        for i in 0..normal.min(12) {
            let value = self.get(memory, i + 1);
            if (0x1_0000..0x1000_0000).contains(&value) {
                let bytes = memory.peek(value & !3, 0x20);
                let hex: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
                let text: String = bytes
                    .iter()
                    .map(|&byte| {
                        if (0x20..0x7F).contains(&byte) {
                            byte as char
                        } else {
                            '.'
                        }
                    })
                    .collect();
                out.push_str(&format!("\n     [{value:#010X}] {hex} {text}"));
            }
        }
        out
    }

    /// header word: command id, normal params, translate params
    fn header(command: u16, normal: u32, translate: u32) -> u32 {
        ((command as u32) << 16) | ((normal & 0x3F) << 6) | (translate & 0x3F)
    }

    /// wipes the words after a reply's own content, up to the handle/param area. A guest's
    /// stub reads the handle slot even when the answer carries none, so a word left over
    /// from an earlier answer becomes a handle the guest then uses: one stale handle here
    /// made the title close a y2r event as if it were a file. Only the first words are
    /// cleared, because the far end of the buffer can hold static buffers the guest still
    /// needs.
    fn clear_from(&self, memory: &mut Memory, start: u32) {
        if std::env::var_os("MIRAI_NO_CLEAR").is_some() {
            return;
        }
        for index in start..=8 {
            self.set(memory, index, 0);
        }
    }

    /// a standard reply: same command id, a zero result word, then `values`
    fn reply(&self, memory: &mut Memory, command: u16, values: &[u32]) {
        self.clear_from(memory, values.len() as u32 + 2);
        self.set(memory, 0, Self::header(command, values.len() as u32 + 1, 0));
        self.set(memory, 1, 0);
        for (i, &value) in values.iter().enumerate() {
            self.set(memory, i as u32 + 2, value);
        }
    }

    /// a failure reply: the result code sits in word 1 and nothing follows it
    fn fail(&self, memory: &mut Memory, command: u16, result: u32) {
        self.clear_from(memory, 2);
        self.set(memory, 0, Self::header(command, 1, 0));
        self.set(memory, 1, result);
    }

    /// a reply whose translate section moves a handle to the caller
    fn reply_with_handle(&self, memory: &mut Memory, command: u16, handle: u32) {
        self.clear_from(memory, 2);
        self.set(memory, 0, Self::header(command, 1, 2));
        self.set(memory, 1, 0);
        self.set(memory, 2, 0x0200_0000); // one handle, moving
        self.set(memory, 3, handle);
    }

    /// a reply whose translate section hands the caller's own mapped buffer back: the result
    /// in word 1, then the descriptor the caller sent and the address the data went to. This
    /// is what `cfg:u GetConfig` sends (`cfg.cpp:643-654`); a zero here would look like a
    /// buffer of size 0.
    fn reply_mapped(&self, memory: &mut Memory, command: u16, descriptor: u32, address: u32) {
        self.clear_from(memory, 4);
        self.set(memory, 0, Self::header(command, 1, 2));
        self.set(memory, 1, 0);
        self.set(memory, 2, descriptor);
        self.set(memory, 3, address);
    }
}

/// Writes one motion sample as both the section's raw sample and its ring entry, with the
/// header a title uses to tell a fresh sample from the one it already read.
fn write_motion(memory: &mut Memory, section: u32, ticks: u64, index: u32, sample: [i16; 3]) {
    let old = memory.read_u32(0, section) as u64 | ((memory.read_u32(0, section + 4) as u64) << 32);
    memory.write_u32(0, section + 8, old as u32);
    memory.write_u32(0, section + 12, (old >> 32) as u32);
    memory.write_u32(0, section, ticks as u32);
    memory.write_u32(0, section + 4, (ticks >> 32) as u32);
    memory.write_u32(0, section + 0x10, index);
    for at in [section + 0x18, section + 0x20 + index * 6] {
        for (i, value) in sample.iter().enumerate() {
            memory.write_u16(0, at + i as u32 * 2, *value as u16);
        }
    }
}

/// The circle pad's direction bits, as the console's input module reports them: bits 28 to
/// 31 of the pad word stand for right, left, up and down, picked by the stick's angle once
/// it is past a radius of 40. A title that reads the pad as keys never sees the stick turn
/// without them, only the raw position in the history entries.
fn circle_pad_bits((x, y): (i16, i16)) -> u32 {
    // the cones the console's hid module uses: 30 and 60 degrees around each axis
    const TAN30: f32 = 0.577_350_3;
    let (x, y) = (x as i32, y as i32);
    let mut bits = 0;
    if x * x + y * y > 40 * 40 {
        let t = (y as f32 / x as f32).abs();
        if x != 0 && t < 1.0 / TAN30 {
            bits |= if x > 0 { 1 << 28 } else { 1 << 29 };
        }
        if x == 0 || t > TAN30 {
            bits |= if y > 0 { 1 << 30 } else { 1 << 31 };
        }
    }
    bits
}

static HOOK_COUNTS: [std::sync::atomic::AtomicU64; 5] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// Counts each override by index; `report_hooks` prints them when a run ends.
pub fn count_hook(address: u32) {
    let index = match address {
        0x0033F34C => 0,
        0x0026CCB4 => 1,
        0x002AD48C => 2,
        0x002E58F4 => 3,
        0x002EB150 => 4,
        _ => return,
    };
    HOOK_COUNTS[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Prints the override counts when `MIRAI_HOOK_COUNT` is set.
pub fn report_hooks() {
    if std::env::var_os("MIRAI_HOOK_COUNT").is_none() {
        return;
    }
    let counts: Vec<u64> = HOOK_COUNTS
        .iter()
        .map(|count| count.load(std::sync::atomic::Ordering::Relaxed))
        .collect();
    eprintln!(
        "hooks: start={} release={} request={} pause={} pause_set={}",
        counts[0], counts[1], counts[2], counts[3], counts[4]
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn album_requests_use_the_active_archive_once() {
        let mut kernel = Kernel::default();
        kernel.request_photo_album();
        assert_eq!(kernel.take_photo_album(), None);
        kernel.archive_root = Some("test save".into());
        assert_eq!(kernel.take_photo_album(), None);
        kernel.request_photo_album();
        assert_eq!(kernel.take_photo_album(), Some("test save".into()));
        assert_eq!(kernel.take_photo_album(), None);
    }

    /// an APT:SendParameter request as the title lays it out: four normal words (sender,
    /// destination, signal, size), the empty object handle, then the static buffer pair (its
    /// descriptor and the address of the parameter behind it)
    fn send_parameter(
        kernel: &mut Kernel,
        memory: &mut Memory,
        buffer: &CommandBuffer,
        destination: u32,
        signal: u32,
        parameter: &[u8],
    ) {
        let at = 0x0FF0_0800u32;
        memory.write(0, at, parameter);
        buffer.set(memory, 0, CommandBuffer::header(0x000C, 4, 4));
        buffer.set(memory, 1, 0x0300);
        buffer.set(memory, 2, destination);
        buffer.set(memory, 3, signal);
        buffer.set(memory, 4, parameter.len() as u32);
        buffer.set(memory, 5, 0);
        buffer.set(memory, 6, 0);
        buffer.set(memory, 7, ((parameter.len() as u32) << 14) | 2);
        buffer.set(memory, 8, at);
        kernel.apt_send_parameter(buffer, memory);
    }

    /// APT:StartLibraryApplet as the title lays it out: four normal words (applet, buffer
    /// size, object, an unused word), then the static buffer pair of the configuration
    fn start_applet(
        kernel: &mut Kernel,
        memory: &mut Memory,
        buffer: &CommandBuffer,
        applet: u32,
        config: &[u8],
    ) {
        let at = 0x0FF0_0C00u32;
        memory.write(0, at, config);
        buffer.set(memory, 0, CommandBuffer::header(0x001E, 4, 2));
        buffer.set(memory, 1, applet);
        buffer.set(memory, 2, config.len() as u32);
        buffer.set(memory, 3, 0);
        buffer.set(memory, 4, 0x0127);
        buffer.set(memory, 5, ((config.len() as u32) << 14) | 2);
        buffer.set(memory, 6, at);
        kernel.apt_start_library_applet(buffer, memory);
    }

    /// The Photo Selector: the title hands the applet its request, then waits for a parameter
    /// back before it takes the capture buffer and calls `StartLibraryApplet`. A host that
    /// answers the request with nothing leaves the title waiting on a blank screen; answering
    /// it the way a closed applet reports itself (`WakeupByExit`, resume event) brings the
    /// title to the start call and back to its own screen, and the album export is asked for
    /// when the applet starts.
    #[test]
    fn the_photo_selector_request_is_answered_and_opens_the_album() {
        let (mut memory, buffer) = buffer_page();
        let mut kernel = Kernel {
            archive_root: Some("test save".into()),
            ..Kernel::default()
        };
        let resume = kernel.create(Object::Event { signaled: false });
        kernel.apt.resume = Some(resume);
        kernel.apt.notify = Some(kernel.create(Object::Event { signaled: false }));

        // PrepareToStartLibraryApplet(0x404); the title asks IsRegistered before it sends
        buffer.set(&mut memory, 0, CommandBuffer::header(0x0018, 1, 0));
        buffer.set(&mut memory, 1, PHOTO_SELECTOR);
        kernel.apt_prepare_library_applet(&buffer, &mut memory);
        assert_eq!(buffer.get(&mut memory, 1), 0);
        buffer.set(&mut memory, 0, CommandBuffer::header(0x0009, 1, 0));
        buffer.set(&mut memory, 1, PHOTO_SELECTOR);
        kernel.apt_is_registered(&buffer, &mut memory);
        assert_eq!(buffer.get(&mut memory, 2), 1, "the applet is loaded");

        send_parameter(
            &mut kernel,
            &mut memory,
            &buffer,
            PHOTO_SELECTOR,
            SIGNAL_REQUEST,
            &[0x5A; 0x20],
        );
        assert_eq!(buffer.get(&mut memory, 1), 0, "the request was taken");
        assert!(
            signaled(&kernel, resume),
            "the resume event wakes the thread waiting for the applet"
        );
        let Some(parameter) = kernel.apt.parameter.clone() else {
            panic!("the title waits for a parameter the host never queues");
        };
        assert_eq!(
            (parameter.sender, parameter.signal),
            (PHOTO_SELECTOR, SIGNAL_WAKEUP_BY_EXIT)
        );
        assert_eq!(
            parameter.data,
            vec![0x5A; 0x20],
            "the request comes back as the closing parameter"
        );
        assert!(parameter.object.is_none());
        assert!(
            kernel.apt.prepared.contains(&PHOTO_SELECTOR),
            "the applet stays registered until it is started"
        );
        assert_eq!(
            kernel.take_photo_album(),
            None,
            "the request alone does not open the album"
        );

        start_applet(
            &mut kernel,
            &mut memory,
            &buffer,
            PHOTO_SELECTOR,
            &[0x33; 0x20],
        );
        assert_eq!(buffer.get(&mut memory, 1), 0);
        assert_eq!(
            kernel.take_photo_album(),
            Some("test save".into()),
            "starting the album applet asks for the export once"
        );
        assert_eq!(kernel.take_photo_album(), None);
        let Some(parameter) = kernel.apt.parameter.clone() else {
            panic!("the title is never told the applet closed");
        };
        assert_eq!(
            (parameter.sender, parameter.signal),
            (PHOTO_SELECTOR, SIGNAL_WAKEUP_BY_EXIT)
        );
        assert_eq!(
            parameter.data,
            vec![0x33; 0x20],
            "the applet closed with its own buffer"
        );
        assert!(parameter.object.is_none());
        assert!(
            !kernel.apt.prepared.contains(&PHOTO_SELECTOR),
            "the applet slot is free again"
        );
        assert!(signaled(&kernel, resume));
    }

    /// Only the Photo Selector gets that handshake: another library applet's request is kept
    /// in the message queue, and starting it closes it without asking for the album.
    #[test]
    fn other_library_applets_keep_their_old_handling() {
        let (mut memory, buffer) = buffer_page();
        let mut kernel = Kernel {
            archive_root: Some("test save".into()),
            ..Kernel::default()
        };
        let resume = kernel.create(Object::Event { signaled: false });
        kernel.apt.resume = Some(resume);
        kernel.apt.notify = Some(kernel.create(Object::Event { signaled: false }));

        const OTHER: u32 = 0x0406;
        buffer.set(&mut memory, 0, CommandBuffer::header(0x0018, 1, 0));
        buffer.set(&mut memory, 1, OTHER);
        kernel.apt_prepare_library_applet(&buffer, &mut memory);
        send_parameter(
            &mut kernel,
            &mut memory,
            &buffer,
            OTHER,
            SIGNAL_REQUEST,
            &[0x77; 0x20],
        );
        assert!(
            !signaled(&kernel, resume),
            "the request does not close another applet"
        );
        assert!(
            kernel.apt.parameter.is_none(),
            "nothing is queued for its request"
        );
        assert_eq!(
            kernel.apt.message.as_ref().map(|m| m.payload.clone()),
            Some(vec![0x77; 0x20])
        );

        start_applet(&mut kernel, &mut memory, &buffer, OTHER, &[]);
        assert_eq!(
            kernel.take_photo_album(),
            None,
            "starting it does not open the album"
        );
        assert!(
            signaled(&kernel, resume),
            "starting another applet still closes it at once"
        );
        let parameter = kernel
            .apt
            .parameter
            .as_ref()
            .expect("the title is told this applet closed");
        assert_eq!(
            (parameter.sender, parameter.signal),
            (OTHER, SIGNAL_WAKEUP_BY_EXIT)
        );
        assert!(parameter.object.is_none());
        assert!(!kernel.apt.prepared.contains(&OTHER));
    }

    /// The software keyboard answers the title's Request with a Response holding a capture
    /// shared block, not with the closing parameter (`swkbd.cpp:22-45`). The title then maps
    /// that block, sends its capture info and starts the keyboard with the text block.
    #[test]
    fn the_keyboard_request_is_answered_with_a_capture_block_response() {
        let (mut memory, buffer) = buffer_page();
        let mut kernel = Kernel::default();
        let resume = kernel.create(Object::Event { signaled: false });
        kernel.apt.resume = Some(resume);

        let mut request = vec![0u8; 0x20];
        request[..4].copy_from_slice(&0x000E_7000u32.to_le_bytes());
        send_parameter(
            &mut kernel,
            &mut memory,
            &buffer,
            0x0401,
            SIGNAL_REQUEST,
            &request,
        );
        assert_eq!(buffer.get(&mut memory, 1), 0);
        assert!(signaled(&kernel, resume));
        let Some(parameter) = kernel.apt.parameter.clone() else {
            panic!("the keyboard request got no answer queued");
        };
        assert_eq!(
            (parameter.sender, parameter.signal),
            (0x0401, SIGNAL_RESPONSE),
            "an applet answers its request with a Response"
        );
        assert!(parameter.data.is_empty(), "a Response has no bytes yet");
        assert!(matches!(
            parameter.object,
            Some(Object::MemoryBlock {
                size: 0x000E_7000,
                mapped: None
            })
        ));
        assert!(
            kernel.keyboard_text().is_none(),
            "only StartLibraryApplet opens the keyboard"
        );

        // The title's GlanceParameter reads the Response and gets a handle for the block.
        let tls = 0x0800_0000u32;
        memory.map("tls", tls, vec![0; PAGE_SIZE], true);
        memory.write_u32(0, tls + 0x180, 0x1000u32 << 14);
        let at = 0x0FF0_0400u32;
        memory.write_u32(0, tls + 0x184, at);
        buffer.set(&mut memory, 0, CommandBuffer::header(0x000E, 2, 0));
        buffer.set(&mut memory, 1, 0x0300);
        buffer.set(&mut memory, 2, 0x1000);
        kernel.apt_parameter(&buffer, &mut memory, tls, false);
        assert_eq!(buffer.get(&mut memory, 1), 0);
        assert_eq!(buffer.get(&mut memory, 2), 0x0401);
        assert_eq!(buffer.get(&mut memory, 3), SIGNAL_RESPONSE);
        assert_eq!(buffer.get(&mut memory, 4), 0);
        assert_eq!(buffer.get(&mut memory, 5), 0x0200_0000);
        let glanced = buffer.get(&mut memory, 6);
        assert!(matches!(
            kernel.get(glanced),
            Some(Object::MemoryBlock {
                size: 0x000E_7000,
                mapped: None
            })
        ));
        assert_eq!(buffer.get(&mut memory, 7), 2);
        assert_eq!(buffer.get(&mut memory, 8), at);
        assert!(
            kernel.apt.parameter.is_some(),
            "GlanceParameter leaves the parameter in the queue"
        );

        // ReceiveParameter takes it and moves another handle to the title.
        buffer.set(&mut memory, 0, CommandBuffer::header(0x000D, 2, 0));
        kernel.apt_parameter(&buffer, &mut memory, tls, true);
        assert_eq!(buffer.get(&mut memory, 1), 0);
        assert_eq!(buffer.get(&mut memory, 2), 0x0401);
        assert_eq!(buffer.get(&mut memory, 3), SIGNAL_RESPONSE);
        let received = buffer.get(&mut memory, 6);
        assert_ne!(received, glanced, "each reply moves its own handle");
        assert!(matches!(
            kernel.get(received),
            Some(Object::MemoryBlock {
                size: 0x000E_7000,
                mapped: None
            })
        ));
        assert!(
            kernel.apt.parameter.is_none(),
            "ReceiveParameter consumes it"
        );
    }

    #[test]
    fn thread_tls_is_private_and_cleared_on_reuse() {
        use crate::layout::{TLS_AREA_VADDR as base, TLS_ENTRY_SIZE, TLS_SLOTS};
        let mut kernel = Kernel::default();
        let mut memory = Memory::new();
        memory.map(".tls", base, vec![0; TLS_ENTRY_SIZE * TLS_SLOTS], true);
        // As in the save tests, only general registers and TLS fields are used.
        let mut ctx: Context = unsafe { std::mem::zeroed() };
        ctx.tls = base;
        memory.write_u32(0, base + 0x80, 42);
        kernel.create_thread(&mut ctx, &mut memory);
        let first = kernel.spawns.pop().unwrap();
        assert_ne!(first.tls, base);
        ctx.tls = first.tls;
        memory.write_u32(0, first.tls + 0x80, 99);
        kernel.create_thread(&mut ctx, &mut memory);
        let second = kernel.spawns.pop().unwrap();
        assert_ne!(second.tls, first.tls);
        assert_eq!(memory.read_u32(0, base + 0x80), 42);
        assert_eq!(memory.read_u32(0, first.tls + 0x80), 99);
        ctx.tls = second.tls;
        kernel.release_thread(first.handle);
        kernel.create_thread(&mut ctx, &mut memory);
        let reused = kernel.spawns.pop().unwrap();
        assert_eq!(reused.tls, first.tls);
        assert_eq!(memory.read_u32(0, reused.tls + 0x80), 0);
    }

    /// a page of guest memory holding an IPC command buffer at its base
    fn buffer_page() -> (Memory, CommandBuffer) {
        let mut memory = Memory::new();
        memory.map("command buffer", 0x0FF0_0000, vec![0; PAGE_SIZE], true);
        (
            memory,
            CommandBuffer {
                base: 0x0FF0_0000,
                pc: 0x0010_0000,
            },
        )
    }

    /// the audio path's own event: the driver registers it for the DSP's interrupts and
    /// then waits on it for the first audio frame, so the clock must raise it
    fn registered_event(kernel: &mut Kernel, memory: &mut Memory, buffer: &CommandBuffer) -> u32 {
        let event = kernel.create(Object::Event { signaled: false });
        buffer.set(memory, 0, CommandBuffer::header(0x0015, 2, 2));
        buffer.set(memory, 1, 0);
        buffer.set(memory, 2, 0);
        buffer.set(memory, 3, 0);
        buffer.set(memory, 4, event);
        kernel.dsp_register_interrupts(buffer, memory);
        event
    }

    fn signaled(kernel: &Kernel, handle: u32) -> bool {
        match kernel.get(handle) {
            Some(Object::Event { signaled }) => *signaled,
            other => panic!("handle {handle:#06X} is {other:?}, not an event"),
        }
    }

    /// the DSP raises an interrupt every audio frame (160 samples at 32,768 Hz), and a
    /// driver that registered its event never sees one unless the host runs that clock
    #[test]
    fn the_audio_clock_signals_the_registered_interrupt_event_once_per_frame() {
        let (mut memory, buffer) = buffer_page();
        let mut kernel = Kernel::default();
        let event = registered_event(&mut kernel, &mut memory, &buffer);
        assert!(
            !signaled(&kernel, event),
            "nothing fires before the clock does"
        );

        // a registered event alone is not enough: the firmware has to be running
        kernel.ticks = AUDIO_FRAME_TICKS;
        kernel.frame(&mut memory);
        assert!(!signaled(&kernel, event), "no firmware, no interrupt");
        assert_eq!(kernel.audio_interrupts, 0);

        kernel.dsp_running = true;
        kernel.ticks = 0;
        kernel.start_audio_clock();
        kernel.ticks = AUDIO_FRAME_TICKS;
        kernel.frame(&mut memory);
        assert!(
            signaled(&kernel, event),
            "the first audio frame wakes the driver"
        );
        assert_eq!(kernel.audio_interrupts, 1);
        assert_eq!(kernel.next_audio, Some(AUDIO_FRAME_TICKS * 2));

        // the next frame is a full audio frame later, not the next call
        *kernel.get_mut(event).unwrap() = Object::Event { signaled: false };
        kernel.ticks = AUDIO_FRAME_TICKS + 1;
        kernel.frame(&mut memory);
        assert!(!signaled(&kernel, event));
        kernel.ticks = AUDIO_FRAME_TICKS * 2;
        kernel.frame(&mut memory);
        assert!(signaled(&kernel, event));
    }

    /// the semaphore mask comes back satisfied, the way the firmware reports it: a driver
    /// that reads 0 after waking treats the wakeup as spurious and goes back to sleep
    #[test]
    fn an_audio_frame_reports_the_registered_semaphore_mask() {
        let (mut memory, buffer) = buffer_page();
        let mut kernel = Kernel {
            dsp_running: true,
            ..Kernel::default()
        };
        kernel.start_audio_clock();

        buffer.set(&mut memory, 0, CommandBuffer::header(0x0017, 1, 0));
        buffer.set(&mut memory, 1, 0x2000);
        kernel.dsp_set_semaphore_mask(&buffer, &mut memory);

        kernel.ticks = AUDIO_FRAME_TICKS;
        kernel.frame(&mut memory);
        assert_eq!(kernel.dsp_semaphore, 0x2000);

        // and it keeps reading back on later frames, not just the first one
        kernel.dsp_semaphore = 0;
        kernel.ticks = AUDIO_FRAME_TICKS * 2;
        kernel.frame(&mut memory);
        assert_eq!(kernel.dsp_semaphore, 0x2000, "the mask still reads back");
    }

    /// a pipe read with nothing queued answers a zero byte count in word 2: the client
    /// reads that count as a length, and garbage there walks a 64 KiB address table
    #[test]
    fn an_empty_pipe_read_answers_a_zero_length() {
        let (mut memory, buffer) = buffer_page();
        let mut kernel = Kernel::default();
        buffer.set(&mut memory, 0, CommandBuffer::header(0x0010, 3, 2));
        kernel.dsp_read_pipe(&buffer, &mut memory, 0x0010, 0x1FF8_2000);
        assert_eq!(
            buffer.get(&mut memory, 0) >> 16,
            0x0010,
            "the same command id"
        );
        assert_eq!(buffer.get(&mut memory, 1), 0, "a success result");
        assert_eq!(buffer.get(&mut memory, 2), 0, "no bytes to read");
    }

    /// ConvertProcessAddressFromDspDram hands back the address the process sees, and the
    /// boot converts a whole table of them before it draws anything
    #[test]
    fn a_dsp_address_converts_into_the_dsp_ram_window() {
        let (mut memory, buffer) = buffer_page();
        let mut kernel = Kernel::default();
        buffer.set(&mut memory, 0, CommandBuffer::header(0x000C, 1, 0));
        buffer.set(&mut memory, 1, 0x0100);
        kernel.dsp_convert_address(&buffer, &mut memory);
        assert_eq!(buffer.get(&mut memory, 2), DSP_RAM_VADDR + 0x200 + 0x40000);
    }

    /// a wait that leaves its event signaled comes back at once for ever: the caller's
    /// `wait, then see what it says` loop then spins instead of sleeping, which is what the
    /// audio thread did 6.7 million times in 2.6 billion instructions
    #[test]
    fn a_wait_over_two_handles_takes_the_event_it_returned() {
        let mut kernel = Kernel::default();
        let event = kernel.create(Object::Event { signaled: true });
        let other = kernel.create(Object::Event { signaled: false });
        let wait = Wait {
            handles: vec![event, other],
            all: false,
            until: None,
            address: None,
        };

        let ready = kernel
            .satisfied(&wait, 0)
            .expect("the signaled event satisfies the wait");
        let taken = kernel.take(&wait, ready);
        assert_eq!((taken.0, taken.1), (0, 0), "the veneer reports index 0");
        assert_eq!(
            taken.2,
            vec![event],
            "the event it woke on is the one taken"
        );
        // the event stays signaled until the released thread loads its context: clearing it
        // here would take the wakeup away before the waiter could see it
        assert!(signaled(&kernel, event), "the take only promises the clear");
        kernel.clear_events(taken.2.clone());
        assert!(!signaled(&kernel, event), "the wait consumed the signal");
        assert!(
            kernel.satisfied(&wait, 0).is_none(),
            "a second wait has nothing to take"
        );

        // waitAll takes nothing until every handle can be taken
        let all = Wait {
            handles: vec![event, other],
            all: true,
            until: None,
            address: None,
        };
        assert!(
            kernel.satisfied(&all, 0).is_none(),
            "one of the two is still unsignaled"
        );
        *kernel.get_mut(event).unwrap() = Object::Event { signaled: true };
        *kernel.get_mut(other).unwrap() = Object::Event { signaled: true };
        let ready = kernel
            .satisfied(&all, 0)
            .expect("both handles are signaled");
        let all_taken = kernel.take(&all, ready);
        kernel.clear_events(all_taken.2.clone());
        assert!(!signaled(&kernel, event));
        assert!(
            !signaled(&kernel, other),
            "waitAll consumes every handle it waited on"
        );
    }

    /// A wait whose deadline passes must answer with the console's timeout code. The AR mode
    /// polls a worker thread's exit with a zero timeout and tests result bits 0..9; an
    /// arbitrary code makes it take the "already exited" branch and leave the worker asleep.
    #[test]
    fn a_timed_out_wait_returns_the_console_timeout_code() {
        let mut kernel = Kernel::default();
        let event = kernel.create(Object::Event { signaled: false });
        let wait = Wait {
            handles: vec![event],
            all: true,
            until: Some(50),
            address: None,
        };
        assert!(kernel.satisfied(&wait, 49).is_none());
        let ready = kernel
            .satisfied(&wait, 50)
            .expect("the deadline has passed");
        assert_eq!(ready, Ready::Timeout);

        let taken = kernel.take(&wait, ready);
        assert_eq!(taken.0, 0x0940_1BFE);
        assert_eq!(taken.1, 0);
        assert!(taken.2.is_empty());
        assert!(
            !signaled(&kernel, event),
            "a timeout leaves the event alone"
        );
    }

    /// `cfg:u GetConfig` puts the block in the caller's mapped buffer and names that buffer in
    /// the reply. The stereo calibration is what the 3D projection scales by, so a reply that
    /// carried only the result word left zeros behind it and the projection became NaN.
    #[test]
    fn a_get_config_reply_copies_the_block_and_returns_the_buffer() {
        let (mut memory, buffer) = buffer_page();
        let mut kernel = Kernel::default();
        let address = 0x0FF0_1000;
        memory.map("block", address, vec![0; PAGE_SIZE], true);

        buffer.set(&mut memory, 1, 0x20);
        buffer.set(&mut memory, 2, 0x0005_0005);
        buffer.set(&mut memory, 3, 0x0000_0020);
        buffer.set(&mut memory, 4, address);
        kernel.cfg_get_config(&buffer, &mut memory);

        assert_eq!(
            buffer.get(&mut memory, 0),
            CommandBuffer::header(0x0001, 1, 2)
        );
        assert_eq!(
            buffer.get(&mut memory, 1),
            0,
            "the result word says success"
        );
        assert_eq!(
            buffer.get(&mut memory, 2),
            0x0000_0020,
            "the caller's descriptor comes back"
        );
        assert_eq!(buffer.get(&mut memory, 3), address);
        let block = memory.peek(address, 0x20);
        assert_eq!(f32::from_le_bytes(block[0..4].try_into().unwrap()), 62.0);
        assert_eq!(f32::from_le_bytes(block[4..8].try_into().unwrap()), 289.0);
    }

    /// a block this host does not model still exists on a console, with zeros in it, and a
    /// console answers with the block rather than a "not found" the title cannot survive
    #[test]
    fn an_unmodelled_block_comes_back_as_zeros_of_the_asked_size() {
        let (mut memory, buffer) = buffer_page();
        let mut kernel = Kernel::default();
        let address = 0x0FF0_1000;
        memory.map("block", address, vec![0xAA; PAGE_SIZE], true);

        buffer.set(&mut memory, 1, 0x1C);
        buffer.set(&mut memory, 2, 0x000A_0000);
        buffer.set(&mut memory, 3, 0x0000_001C);
        buffer.set(&mut memory, 4, address);
        kernel.cfg_get_config(&buffer, &mut memory);

        assert_eq!(
            buffer.get(&mut memory, 1),
            0,
            "the title must not see a failure"
        );
        assert_eq!(
            memory.peek(address, 0x1C),
            vec![0; 0x1C],
            "the block reads back as zeros, not as whatever the caller left there"
        );
        assert_eq!(
            memory.peek(address + 0x1C, 4),
            vec![0xAA; 4],
            "only the asked-for size is written"
        );
    }

    #[test]
    fn wave_gain_tracks_song_se_without_compounding_or_affecting_bgm() {
        let mut memory = Memory::new();
        let mut kernel = Kernel::default();
        let voice = 0x0822_3000;
        let sound = 0x0100_01ED;
        memory.map("wave", voice, vec![0; PAGE_SIZE], true);
        memory.write_u32(0, voice + 0x9C, sound);
        kernel.slot_voice[2] = voice;
        kernel.channel_sounds[2] = Some(ChannelSound {
            sound,
            player: None,
            host: 2,
            gain: 0.8,
            started: true,
            dsp_voices: Vec::new(),
            loop_start: 0,
            engine_looped: false,
        });
        kernel.audio.channels[1].gain = 0.7;
        for scale in [1.0_f32, 0.5, 0.5, 0.0, 1.0] {
            memory.write_u32(0, voice + 0xA4, scale.to_bits());
            kernel.follow_wave_gain(&mut memory);
            assert_eq!(kernel.audio.channels[2].gain, 0.8 * scale);
            assert_eq!(kernel.audio.channels[1].gain, 0.7);
        }
        memory.write_u32(0, voice + 0x9C, sound + 1);
        memory.write_u32(0, voice + 0xA4, 0);
        kernel.follow_wave_gain(&mut memory);
        assert_eq!(kernel.audio.channels[2].gain, 0.8);
    }

    #[test]
    fn changing_refresh_preserves_elapsed_time_and_audio_deadlines() {
        let mut memory = Memory::new();
        let mut kernel = Kernel::default();
        kernel.gsp.next_frame = Some(FRAME_TICKS);
        kernel.next_audio = Some(AUDIO_FRAME_TICKS);
        let fast = FRAME_TICKS / 2;
        kernel.ticks = 1234;
        kernel.set_display_ticks(fast);
        assert_eq!(kernel.gsp.next_frame, Some(fast));
        assert_eq!(kernel.next_audio, Some(AUDIO_FRAME_TICKS));
        for i in 1..=12 {
            kernel.ticks = i * fast;
            kernel.frame(&mut memory);
        }
        assert_eq!(kernel.frames, 12);
        assert_eq!(kernel.audio_interrupts, kernel.ticks / AUDIO_FRAME_TICKS);
        assert_eq!(kernel.gain_ticks, kernel.ticks % FRAME_TICKS);
        kernel.set_display_ticks(FRAME_TICKS);
        assert_eq!(kernel.gsp.next_frame, Some(kernel.ticks + FRAME_TICKS));
    }

    #[test]
    fn a_late_sample_reaches_the_current_frame_without_a_second_interrupt() {
        const BASE: u32 = 0x1000_2000;
        let mut memory = Memory::new();
        memory.map("hid block", BASE, vec![0; HID_BLOCK_SIZE as usize], true);
        let mut kernel = Kernel {
            hid_address: Some(BASE),
            hid_tick_frames: false,
            hid_hz: 234,
            hid_script: Vec::new(),
            hid_pad_script: Vec::new(),
            ..Kernel::default()
        };
        let event = kernel.create(Object::Event { signaled: false });
        kernel.hid_events.push(event);
        kernel.gsp.next_frame = Some(FRAME_TICKS);
        kernel.ticks = FRAME_TICKS;
        kernel.frame(&mut memory);
        assert!(signaled(&kernel, event));
        kernel.force_event(event, false);
        // Simulate returning to the main loop from an idle clock jump, without executing any
        // game instruction in between.
        kernel.frame(&mut memory);
        let batch = kernel.hid_batch().unwrap();
        kernel.set_pad_events(&[(batch.last, 1)]);
        kernel.set_touch_events(&[(batch.last, Some((123, 87)))]);
        kernel.publish_hid(&mut memory);
        kernel.publish_hid(&mut memory);
        assert!(!signaled(&kernel, event));
        assert_eq!(kernel.hid_pad_index, 4);
        assert_eq!(kernel.hid_touch_index, 4);
        assert_eq!(memory.read_u32(0, BASE + 0x28 + 3 * 16), 0);
        assert_eq!(memory.read_u32(0, BASE + 0x28 + 4 * 16 + 4), 1);
        assert_eq!(memory.read_u32(0, BASE + 0xC8 + 4 * 8 + 4), 1);
        assert!(kernel.hid_pad_events.is_empty() && kernel.hid_touch_events.is_empty());
    }

    /// A press and a release that both happened between two frames are two entries in the
    /// touch history. As one state polled at the frame's end, the frame carried no touch at
    /// all and a title reading the newest valid sample saw the tap never happen.
    #[test]
    fn a_tap_inside_one_frame_keeps_its_press_and_release() {
        const BASE: u32 = 0x1000_2000;
        let mut memory = Memory::new();
        memory.map("hid block", BASE, vec![0; HID_BLOCK_SIZE as usize], true);
        let mut kernel = Kernel {
            hid_address: Some(BASE),
            hid_hz: 234,
            hid_script: Vec::new(),
            hid_pad_script: Vec::new(),
            ..Kernel::default()
        };
        kernel.gsp.next_frame = Some(FRAME_TICKS);
        kernel.ticks = FRAME_TICKS;
        kernel.frame(&mut memory);
        kernel.publish_hid(&mut memory);
        let word = |memory: &Memory, address: u32| {
            u32::from_le_bytes(memory.peek(address, 4).try_into().unwrap())
        };
        // the window saw the press and let go 1 ms later, both handed over for the frame that
        // is about to run
        let frame_end = kernel.ticks;
        kernel.set_touch_events(&[(frame_end, Some((10, 20))), (frame_end + 268_112, None)]);
        kernel.ticks += FRAME_TICKS;
        kernel.frame(&mut memory);
        kernel.publish_hid(&mut memory);
        let entry = |index: u32| BASE + 0xC8 + index * 8;
        let pressed = (0..8).any(|index| {
            word(&memory, entry(index)) == 10 | (20 << 16) && word(&memory, entry(index) + 4) == 1
        });
        assert!(pressed, "the press is in the history");
        let released = (0..8).any(|index| {
            word(&memory, entry(index)) == 10 | (20 << 16) && word(&memory, entry(index) + 4) == 0
        });
        assert!(
            released,
            "the release is there too, keeping the position the way a console reports it"
        );
    }

    /// A button pressed and let go between two frames reaches the title as two pad entries:
    /// one holding it and one cleared, each carrying the bit in its changed word. Polled as
    /// one state, the frame carried only the release and the tap never happened.
    #[test]
    fn a_quick_button_tap_reaches_the_pad_history() {
        const BASE: u32 = 0x1000_2000;
        const A: u32 = 1;
        let mut memory = Memory::new();
        memory.map("hid block", BASE, vec![0; HID_BLOCK_SIZE as usize], true);
        let mut kernel = Kernel {
            hid_address: Some(BASE),
            hid_hz: 234,
            hid_script: Vec::new(),
            hid_pad_script: Vec::new(),
            ..Kernel::default()
        };
        kernel.gsp.next_frame = Some(FRAME_TICKS);
        kernel.ticks = FRAME_TICKS;
        kernel.frame(&mut memory);
        kernel.publish_hid(&mut memory);
        // the window saw the press and the release 1 ms apart, both handed over for the frame
        // that is about to run
        let frame_end = kernel.ticks;
        kernel.set_pad_events(&[(frame_end, A), (frame_end + 268_112, 0)]);
        kernel.ticks += FRAME_TICKS;
        kernel.frame(&mut memory);
        kernel.publish_hid(&mut memory);
        let word = |memory: &Memory, address: u32| {
            u32::from_le_bytes(memory.peek(address, 4).try_into().unwrap())
        };
        let entry = |index: u32| BASE + 0x28 + index * 16;
        let pressed = (0..8)
            .any(|index| word(&memory, entry(index)) == A && word(&memory, entry(index) + 4) == A);
        assert!(pressed, "the press is in the history, with its bit changed");
        let released = (0..8)
            .any(|index| word(&memory, entry(index)) == 0 && word(&memory, entry(index) + 8) == A);
        assert!(
            released,
            "the release is there too, with the bit in the changed word"
        );
    }

    /// A 120 Hz frame can publish one HID sample. A chord and its release seen between two
    /// frames then land on that sample together; every distinct transition still needs its
    /// own entry so the title's three-entry lookback sees both buttons held and then released.
    #[test]
    fn a_chord_collapsed_into_one_sample_stays_in_the_three_entry_lookback() {
        const BASE: u32 = 0x1000_2000;
        const FACE: u32 = 1; // A
        const DPAD: u32 = 1 << 5; // left
        const CHORD: u32 = FACE | DPAD;
        let period = 268_111_856 / 234;
        let word = |memory: &Memory, address: u32| {
            u32::from_le_bytes(memory.peek(address, 4).try_into().unwrap())
        };
        let run = |events: &[u32]| {
            let mut memory = Memory::new();
            memory.map("hid block", BASE, vec![0; HID_BLOCK_SIZE as usize], true);
            let mut kernel = Kernel {
                hid_address: Some(BASE),
                hid_hz: 234,
                hid_script: Vec::new(),
                hid_pad_script: Vec::new(),
                ..Kernel::default()
            };
            // One ordinary sample establishes the pre-chord state.
            kernel.hid_pending = Some(HidBatch {
                first: period,
                last: period,
                period,
            });
            kernel.publish_hid(&mut memory);
            // A single-sample batch, with every chord edge collapsed onto its sample tick.
            let tick = 2 * period;
            kernel.set_pad_events(&events.iter().map(|&mask| (tick, mask)).collect::<Vec<_>>());
            kernel.hid_pending = Some(HidBatch {
                first: tick,
                last: tick,
                period,
            });
            kernel.publish_hid(&mut memory);
            let mut recent = Vec::with_capacity(3);
            for back in 0..3 {
                let index = (kernel.hid_pad_index as usize + 8 - back) % 8;
                recent.push(word(&memory, BASE + 0x28 + index as u32 * 16));
            }
            (recent, word(&memory, BASE + 0x1C), kernel.hid_pad_index)
        };

        for (name, key, chord, events) in [
            ("release D-pad first", FACE, true, &[CHORD, FACE, 0][..]),
            (
                "release face button first",
                DPAD,
                true,
                &[CHORD, DPAD, 0][..],
            ),
            ("single key", FACE, false, &[FACE, 0][..]),
        ] {
            let (recent, current, index) = run(events);
            assert_eq!(current, 0, "{name}: the final state is released");
            assert_eq!(recent[0], 0, "{name}: the newest entry is the release");
            assert!(
                recent.contains(&key),
                "{name}: the three-entry lookback keeps the key state in {recent:x?}"
            );
            if chord {
                assert!(
                    recent.contains(&CHORD),
                    "{name}: the three-entry lookback keeps both keys in {recent:x?}"
                );
            }
            assert_eq!(
                recent.windows(2).filter(|pair| pair[0] == pair[1]).count(),
                0,
                "{name}: collapsed transitions do not repeat a sample: {recent:x?}"
            );
            assert_eq!(
                index,
                events.len() as u32 + 1,
                "{name}: each distinct transition takes one entry"
            );
        }
    }

    /// Repeated masks do not take extra history entries, and transitions that already land on
    /// separate samples keep one entry per sample.
    #[test]
    fn pad_history_does_not_repeat_samples() {
        const BASE: u32 = 0x1000_2000;
        const FACE: u32 = 1;
        const CHORD: u32 = FACE | (1 << 5);
        let period = 268_111_856 / 234;
        let word = |memory: &Memory, address: u32| {
            u32::from_le_bytes(memory.peek(address, 4).try_into().unwrap())
        };
        let run = |events: &[(u64, u32)], batch: HidBatch| {
            let mut memory = Memory::new();
            memory.map("hid block", BASE, vec![0; HID_BLOCK_SIZE as usize], true);
            let mut kernel = Kernel {
                hid_address: Some(BASE),
                hid_hz: 234,
                hid_script: Vec::new(),
                hid_pad_script: Vec::new(),
                ..Kernel::default()
            };
            kernel.hid_pending = Some(HidBatch {
                first: 1,
                last: 1,
                period,
            });
            kernel.publish_hid(&mut memory);
            kernel.hid_pad_events.extend_from_slice(events);
            kernel.hid_pending = Some(batch);
            kernel.publish_hid(&mut memory);
            let mut recent = Vec::with_capacity(3);
            for back in 0..3 {
                let index = (kernel.hid_pad_index as usize + 8 - back) % 8;
                recent.push(word(&memory, BASE + 0x28 + index as u32 * 16));
            }
            (recent, kernel.hid_pad_index)
        };

        let tick = 4 * period;
        let (recent, index) = run(
            &[
                (tick, CHORD),
                (tick, CHORD),
                (tick, FACE),
                (tick, FACE),
                (tick, 0),
                (tick, 0),
            ],
            HidBatch {
                first: tick,
                last: tick,
                period,
            },
        );
        assert_eq!(recent, [0, FACE, CHORD]);
        assert_eq!(
            index, 4,
            "only the three distinct transitions moved the index"
        );

        let first = 4 * period;
        let (recent, index) = run(
            &[(first, CHORD), (first + period, 0)],
            HidBatch {
                first,
                last: first + period,
                period,
            },
        );
        assert_eq!(recent, [0, CHORD, 0]);
        assert_eq!(index, 3, "one entry for each of the two samples");
    }

    /// The direction bits cover the four axes and both diagonals, and the radius the console
    /// waits for: a stick inside 40 is at rest as far as the keys are concerned.
    #[test]
    fn the_stick_reports_its_direction_bits() {
        assert_eq!(circle_pad_bits((0, 0)), 0);
        assert_eq!(circle_pad_bits((30, 0)), 0, "inside the radius");
        assert_eq!(circle_pad_bits((50, 0)), 1 << 28);
        assert_eq!(circle_pad_bits((-50, 0)), 1 << 29);
        assert_eq!(circle_pad_bits((0, 50)), 1 << 30);
        assert_eq!(circle_pad_bits((0, -50)), 1 << 31);
        assert_eq!(circle_pad_bits((50, 50)), (1 << 28) | (1 << 30));
        assert_eq!(
            circle_pad_bits((90, 32)),
            1 << 28,
            "a shallow run is right only"
        );
    }

    /// A turned stick reaches the pad word the title reads, with the direction in the changed
    /// bits too, so an edge-triggered check sees it.
    #[test]
    fn a_turned_stick_reaches_the_pad_word() {
        const BASE: u32 = 0x1000_2000;
        let mut memory = Memory::new();
        memory.map("hid block", BASE, vec![0; HID_BLOCK_SIZE as usize], true);
        let mut kernel = Kernel {
            hid_address: Some(BASE),
            hid_hz: 234,
            hid_script: Vec::new(),
            hid_pad_script: Vec::new(),
            ..Kernel::default()
        };
        kernel.gsp.next_frame = Some(FRAME_TICKS);
        kernel.set_circle_pad(100, 0);
        kernel.ticks = FRAME_TICKS;
        kernel.frame(&mut memory);
        kernel.publish_hid(&mut memory);
        let word = |memory: &Memory, address: u32| {
            u32::from_le_bytes(memory.peek(address, 4).try_into().unwrap())
        };
        assert_eq!(word(&memory, BASE + 0x1C) & (1 << 28), 1 << 28);
        let seen = (0..8).any(|index| {
            let entry = BASE + 0x28 + index * 16;
            word(&memory, entry) & (1 << 28) != 0 && word(&memory, entry + 4) & (1 << 28) != 0
        });
        assert!(seen, "the direction bit is in the history with its change");
    }

    /// a keyboard the title started: its configuration at the offset the text goes to, and the
    /// shared block it handed over, mapped or not
    fn started_keyboard(
        kernel: &mut Kernel,
        initial: u32,
        button: u32,
        text: &str,
        mapped: Option<u32>,
    ) -> u32 {
        let block = kernel.create(Object::MemoryBlock {
            mapped,
            size: KEYBOARD_CONFIG as u32,
        });
        let mut config = vec![0u8; KEYBOARD_CONFIG];
        // the offset into the block the title wants the text at
        set_config_word(&mut config, 0x120, initial);
        // which buttons the keyboard offers: 1 is a dual-button keyboard
        set_config_word(&mut config, 0x04, button);
        kernel.apt.keyboard = Some(Keyboard {
            config,
            block,
            text: text.to_owned(),
        });
        block
    }

    /// A ReceiveParameter the title issues while the keyboard is open waits for the keyboard's
    /// result: answering "no data" at once makes the title stop waiting for the name.
    #[test]
    fn a_receive_while_the_keyboard_is_open_waits_for_its_result() {
        let (mut memory, buffer) = buffer_page();
        let mut kernel = Kernel::default();
        let resume = kernel.create(Object::Event { signaled: false });
        kernel.apt.resume = Some(resume);
        let block_address = 0x0800_0000;
        memory.map("keyboard block", block_address, vec![0; PAGE_SIZE], true);
        started_keyboard(&mut kernel, 0x20, 0, "", Some(block_address));

        // the title waits for the applet's result after StartLibraryApplet: the receive is
        // held until the keyboard closes instead of being answered "no data"
        let tls = 0x0FF0_2000;
        memory.map("tls", tls, vec![0; PAGE_SIZE], true);
        memory.write_u32(0, tls + 0x180, 0x400u32 << 14);
        let result = 0x0800_0800;
        memory.write_u32(0, tls + 0x184, result);
        buffer.set(&mut memory, 0, CommandBuffer::header(0x000D, 2, 0));
        buffer.set(&mut memory, 1, 0x0300);
        buffer.set(&mut memory, 2, 0x400);
        kernel.apt_parameter(&buffer, &mut memory, tls, true);
        assert!(
            kernel.apt.pending_receive.is_some(),
            "the receive is waiting for the keyboard"
        );
        assert!(
            kernel.blocked.is_some(),
            "the calling thread is parked on the keyboard's result"
        );
        assert!(
            !signaled(&kernel, resume),
            "the parameter event is not signalled for a call that is still waiting"
        );

        kernel.keyboard_set_text("MIKURIN".to_owned());
        assert!(kernel.keyboard_finish(&mut memory));
        assert!(kernel.apt.pending_receive.is_none());
        assert!(
            kernel.apt.parameter.is_none(),
            "the result went straight to the waiting receive"
        );
        assert!(
            !signaled(&kernel, resume),
            "no empty queue is left for the event thread to glance at"
        );
        let wake = kernel
            .apt
            .receive_event
            .expect("the waiting thread's event");
        assert!(signaled(&kernel, wake), "the waiting receive is released");
        assert_eq!(
            buffer.get(&mut memory, 0),
            CommandBuffer::header(0x000D, 4, 4)
        );
        assert_eq!(buffer.get(&mut memory, 1), 0);
        assert_eq!(buffer.get(&mut memory, 2), 0x0401);
        assert_eq!(buffer.get(&mut memory, 3), SIGNAL_WAKEUP_BY_EXIT);
        assert_eq!(buffer.get(&mut memory, 4), 0x400, "the config comes back");
        assert_eq!(buffer.get(&mut memory, 5), 0x0200_0000);
        assert_eq!(
            buffer.get(&mut memory, 6),
            0,
            "the closing parameter has no object"
        );
        assert_eq!(buffer.get(&mut memory, 7), (0x400 << 14) | 2);
        assert_eq!(buffer.get(&mut memory, 8), result);
        let config = memory.peek(result, 0x400);
        assert_eq!(config_word(&config, 0x144), 0x20);
        assert_eq!(
            u16::from_le_bytes(config[0x148..0x14A].try_into().unwrap()),
            7
        );
        assert_eq!(
            memory.peek(block_address + 0x20, 16),
            [0x4D, 0, 0x49, 0, 0x4B, 0, 0x55, 0, 0x52, 0, 0x49, 0, 0x4E, 0, 0, 0],
            "MIKURIN as UTF-16LE, terminator included"
        );
    }

    /// The name box hands the whole string over in one write: `keyboard_finish` puts a UTF-16
    /// string (terminator included) at the offset the title asked for, then reports the offset,
    /// the length and the button in the config the title gets back.
    #[test]
    fn the_name_box_writes_its_whole_text_into_the_block_once() {
        let mut memory = Memory::new();
        let block_address = 0x0800_0000;
        memory.map("keyboard block", block_address, vec![0; PAGE_SIZE], true);
        let mut kernel = Kernel::default();
        started_keyboard(&mut kernel, 0x20, 1, "", Some(block_address));

        // the box replaces everything typed so far, not just the last character
        kernel.keyboard_set_text("ミク".to_owned());
        assert_eq!(kernel.keyboard_text(), Some("ミク"));
        assert!(kernel.keyboard_finish(&mut memory), "the keyboard was open");
        assert_eq!(kernel.keyboard_text(), None, "the keyboard is closed");

        let written = memory.peek(block_address + 0x20, 6);
        assert_eq!(
            written,
            [0xDF, 0x30, 0xAF, 0x30, 0x00, 0x00],
            "ミク as UTF-16LE, terminator included"
        );

        let Some(parameter) = kernel.apt.parameter.take() else {
            panic!("the title was never told the keyboard closed");
        };
        assert_eq!(parameter.sender, 0x0401, "the software keyboard's id");
        assert_eq!(parameter.signal, SIGNAL_WAKEUP_BY_EXIT);
        let config = parameter.data;
        assert_eq!(config_word(&config, 0x144), 0x20, "where the text starts");
        assert_eq!(
            u16::from_le_bytes(config[0x148..0x14A].try_into().unwrap()),
            2,
            "how many characters"
        );
        assert_eq!(
            config_word(&config, 0x138),
            1,
            "the left button of a dual-button keyboard"
        );
    }

    /// A block nobody mapped yet keeps the text until the title maps it, and the box never holds
    /// more than the field takes.
    #[test]
    fn the_name_box_keeps_an_unmapped_block_and_stops_at_the_limit() {
        let mut memory = Memory::new();
        let mut kernel = Kernel::default();
        let block = started_keyboard(&mut kernel, 0, 0, "", None);

        kernel.keyboard_set_text("ミ".repeat(KEYBOARD_TEXT_LIMIT + 5));
        let held = kernel.keyboard_text().expect("the keyboard is open");
        assert_eq!(held.chars().count(), KEYBOARD_TEXT_LIMIT);

        assert!(kernel.keyboard_finish(&mut memory));
        let contents = kernel
            .block_contents
            .get(&block)
            .expect("the text waits in the block");
        let at = 0;
        assert_eq!(
            &contents[at..at + 4],
            &[0xDF, 0x30, 0xDF, 0x30],
            "the first two ミ as UTF-16LE"
        );
        assert_eq!(
            contents[KEYBOARD_TEXT_LIMIT * 2],
            0,
            "the string ends with the terminator"
        );
    }
}
