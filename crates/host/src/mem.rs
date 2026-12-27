//! The guest's 32-bit address space, owned by the host.
//!
//! Two 2^20-entry page tables (`read_pages` / `write_pages`) are what generated code
//! dereferences directly; everything else — unmapped pages, page-crossing accesses and
//! writes to read-only ranges — comes back through the `Host` callbacks. That is the
//! contract recomp.h documents; keeping a region list behind the tables is what those
//! callbacks consult.
//!
//! Guest buffers never move: each range is one `Box<[u8]>`, and the page tables point
//! into it. Ranges are page-aligned in guest space and page-multiple in size, so a
//! direct page access can never run off the end of its own buffer.

/// `MIRAI_WWRITE`: the one word whose writes are reported, with the pc that made them.
/// Read once — a watch inside `write` would otherwise pay for an env lookup per store.
fn write_watch() -> Option<u32> {
    static WATCH: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *WATCH.get_or_init(|| {
        let text = std::env::var_os("MIRAI_WWRITE")?;
        let text = text.to_string_lossy();
        Some(u32::from_str_radix(text.trim_start_matches("0x"), 16).unwrap_or(0) & !3)
    })
}

/// `MIRAI_TRACE_WRITE=<base>:<len>`, the window whose writes the host reports with a pc.
/// Both probes only see writes that reach the host, so `map` leaves the pages they name
/// out of the fast write table: generated code then calls back for every store there,
/// which is what makes the writing pc exact instead of block-level.
fn traced_window() -> Option<(u32, u32)> {
    static WINDOW: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *WINDOW.get_or_init(|| {
        if let Some(watch) = write_watch() {
            return Some((watch, 4));
        }
        let text = std::env::var_os("MIRAI_TRACE_WRITE")?;
        let text = text.to_string_lossy();
        let (base, size) = text.split_once(':')?;
        let parse =
            |text: &str| u32::from_str_radix(text.trim_start_matches("0x"), 16).unwrap_or(0);
        let (base, size) = (parse(base) & !3, parse(size).max(4));
        Some((base, size))
    })
}

/// `MIRAI_TRACE_READ=<base>:<len>`: the window whose reads the host reports with the reading
/// pc. Same trick as the write trace — the pages are left out of the fast read table so every
/// load there comes back through `read`, which is where the pc is known. Used to find the code
/// that consumes a structure whose address is known but whose reader is not.
fn read_traced_window() -> Option<(u32, u32)> {
    static WINDOW: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *WINDOW.get_or_init(|| {
        let text = std::env::var_os("MIRAI_TRACE_READ")?;
        let text = text.to_string_lossy();
        let (base, size) = text.split_once(':')?;
        let parse =
            |text: &str| u32::from_str_radix(text.trim_start_matches("0x"), 16).unwrap_or(0);
        let (base, size) = (parse(base) & !3, parse(size).max(4));
        Some((base, size))
    })
}

/// `MIRAI_READ_PC=<lo>:<hi>`: report every read whose *accessing* pc falls in the range,
/// whatever address it touches. Unlike `MIRAI_TRACE_READ` this asks "what does this code
/// read", which is the question when the address is the unknown. `MIRAI_READ_PC_LIMIT`
/// caps the lines (default 200); the counter is reported once the cap is reached.
fn read_pc_window() -> Option<(u32, u32)> {
    static WINDOW: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *WINDOW.get_or_init(|| {
        let text = std::env::var_os("MIRAI_READ_PC")?;
        let text = text.to_string_lossy();
        let (lo, hi) = text.split_once(':')?;
        let parse =
            |text: &str| u32::from_str_radix(text.trim_start_matches("0x"), 16).unwrap_or(0);
        Some((parse(lo), parse(hi)))
    })
}

fn read_pc_limit() -> u64 {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("MIRAI_READ_PC_LIMIT")
            .ok()
            .and_then(|text| text.parse().ok())
            .unwrap_or(200)
    })
}

static READ_PC_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `MIRAI_HID_WATCH`: the input block the title maps, watched from the moment the kernel hands
/// it an address. A title that stops polling its input keeps drawing its last picture, which is
/// indistinguishable from "the input never arrived" until the reads are counted.
static HID_BASE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static HID_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static HID_LAST_FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static HID_LAST_PAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);
static HID_LAST_TOUCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);
static HID_LAST_TOUCH_VALID: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(u32::MAX);

/// Which halfword of the input block the title reads, how often, and from where. The block has
/// one fixed layout on the console, so the offsets that get read name the part of the input the
/// title is actually watching: a menu that never looks at the touch word cannot be moved by a
/// touch, whatever the host puts there. Halfword granularity, because the touch position is two
/// `u16`s and a probe that only counted word loads would miss the reads that matter most.
const HID_HALFWORDS: usize = 0x800;
static HID_OFF_COUNT: [std::sync::atomic::AtomicU64; HID_HALFWORDS] =
    [const { std::sync::atomic::AtomicU64::new(0) }; HID_HALFWORDS];
static HID_OFF_PC: [std::sync::atomic::AtomicU32; HID_HALFWORDS] =
    [const { std::sync::atomic::AtomicU32::new(0) }; HID_HALFWORDS];
static HID_OFF_SEEN: [std::sync::atomic::AtomicU64; HID_HALFWORDS] =
    [const { std::sync::atomic::AtomicU64::new(0) }; HID_HALFWORDS];
/// Which code reads the touch half of the input block, by pc. Every frame reads it whether the
/// screen above is alive or not, so counting the reads alone cannot tell a working menu from a
/// dead one; counting *who* reads it can, because the screen's own hit test is a reader of its
/// own and shows up beside the sampler.
const TOUCH_PC_SLOTS: usize = 0x400;
static TOUCH_PC_COUNT: [std::sync::atomic::AtomicU64; TOUCH_PC_SLOTS] =
    [const { std::sync::atomic::AtomicU64::new(0) }; TOUCH_PC_SLOTS];
static TOUCH_PC_SEEN: [std::sync::atomic::AtomicU64; TOUCH_PC_SLOTS] =
    [const { std::sync::atomic::AtomicU64::new(0) }; TOUCH_PC_SLOTS];
static TOUCH_PC_TAG: [std::sync::atomic::AtomicU32; TOUCH_PC_SLOTS] =
    [const { std::sync::atomic::AtomicU32::new(0) }; TOUCH_PC_SLOTS];
static TOUCH_PC_THREAD: [std::sync::atomic::AtomicU32; TOUCH_PC_SLOTS] =
    [const { std::sync::atomic::AtomicU32::new(0) }; TOUCH_PC_SLOTS];

/// A write probe for one code address: `MIRAI_PC_WRITES=<pc>` counts every 4-byte store that
/// pc makes, by address. The title's hid sampler copies the input block into its own state,
/// and which address it lands at is where the screens that take input read it back from.
static PROBE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PROBE_PC: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static PROBE_WRITES: std::sync::Mutex<Vec<(u32, u32, u32)>> = std::sync::Mutex::new(Vec::new());

/// Reads the probe settings once, from `Memory::new`.
fn init_probes() {
    let pc = std::env::var("MIRAI_PC_WRITES")
        .ok()
        .and_then(|text| u32::from_str_radix(text.trim_start_matches("0x"), 16).ok());
    if let Some(pc) = pc {
        PROBE_PC.store(pc, std::sync::atomic::Ordering::Relaxed);
        PROBE_ON.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The probe's findings, as a line for the dump.
fn probe_report() {
    if !PROBE_ON.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let list = PROBE_WRITES
        .lock()
        .map(|list| list.clone())
        .unwrap_or_default();
    let mut sorted = list;
    sorted.sort_by_key(|entry| std::cmp::Reverse(entry.2));
    let listed: Vec<String> = sorted
        .iter()
        .take(12)
        .map(|(address, value, count)| format!("{address:#010X}={value:#010X} x{count}"))
        .collect();
    eprintln!(
        "probe: pc={:#010X} writes to {}",
        PROBE_PC.load(std::sync::atomic::Ordering::Relaxed),
        if listed.is_empty() {
            "nothing".to_string()
        } else {
            listed.join(" ")
        }
    );
}
/// Starts watching the input block at ase. Called by the kernel once the block is mapped.
pub fn watch_hid(base: u32) {
    HID_BASE.store(base, std::sync::atomic::Ordering::Relaxed);
}

/// What the probe saw, printed on demand next to the thread dump. The offset table is a delta
/// against the previous report, so two dumps in one run say what *changed* between them — the
/// screen where input works and the screen where it does not.
pub fn hid_report() {
    if let Some(count) = std::env::var_os("MIRAI_GPU_DRAWS_ON_DUMP")
        .and_then(|text| text.to_string_lossy().parse::<u64>().ok())
    {
        crate::gpu::DRAWS_ARMED.store(count, std::sync::atomic::Ordering::Relaxed);
    }
    probe_report();
    {
        let mut found: Vec<(u64, u32, u32)> = Vec::new();
        for slot in 0..TOUCH_PC_SLOTS {
            let total = TOUCH_PC_COUNT[slot].load(std::sync::atomic::Ordering::Relaxed);
            let seen = TOUCH_PC_SEEN[slot].swap(total, std::sync::atomic::Ordering::Relaxed);
            if total != seen {
                found.push((
                    total - seen,
                    TOUCH_PC_TAG[slot].load(std::sync::atomic::Ordering::Relaxed),
                    TOUCH_PC_THREAD[slot].load(std::sync::atomic::Ordering::Relaxed),
                ));
            }
        }
        found.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        let listed: Vec<String> = found
            .iter()
            .take(10)
            .map(|(count, pc, thread)| format!("pc={pc:#010X} thread={thread:#06X} x{count}"))
            .collect();
        if !listed.is_empty() {
            eprintln!("hid touch readers: {}", listed.join(" | "));
        }
    }
    eprintln!(
        "gpu: lists={} draws={} frame={}",
        crate::gpu::LISTS_DONE.load(std::sync::atomic::Ordering::Relaxed),
        crate::gpu::DRAWS_DONE.load(std::sync::atomic::Ordering::Relaxed),
        crate::kernel::FRAME.load(std::sync::atomic::Ordering::Relaxed),
    );
    let base = HID_BASE.load(std::sync::atomic::Ordering::Relaxed);
    if base == 0 {
        return;
    }
    eprintln!(
        "hid: {base:#010X} reads={} last_read_frame={} now_frame={}",
        HID_READS.load(std::sync::atomic::Ordering::Relaxed),
        HID_LAST_FRAME.load(std::sync::atomic::Ordering::Relaxed),
        crate::kernel::FRAME.load(std::sync::atomic::Ordering::Relaxed),
    );
    let mut parts = Vec::new();
    for index in 0..HID_HALFWORDS {
        let total = HID_OFF_COUNT[index].load(std::sync::atomic::Ordering::Relaxed);
        let seen = HID_OFF_SEEN[index].swap(total, std::sync::atomic::Ordering::Relaxed);
        if total != seen {
            let pc = HID_OFF_PC[index].load(std::sync::atomic::Ordering::Relaxed);
            parts.push(format!(
                "+{:#05X} x{} pc={pc:#010X}",
                index * 2,
                total - seen
            ));
        }
    }
    if !parts.is_empty() {
        eprintln!("hid offsets: {}", parts.join(" | "));
    }
}

/// `MIRAI_SLOW_READS=heap|all`: leave those ranges out of the fast read table so every load
/// reaches `read`, which is what gives `MIRAI_READ_PC` a pc to filter on. Slower, by design.
fn slow_reads(name: &str) -> bool {
    static MODE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let mode = MODE.get_or_init(|| {
        std::env::var("MIRAI_SLOW_READS")
            .ok()
            .map(|text| text.trim().to_ascii_lowercase())
    });
    match mode.as_deref() {
        Some("all") => true,
        Some("heap") => name == "heap",
        _ => false,
    }
}

/// `MIRAI_TRACE_NAN[=<n>]`: log the first `n` (default 20) four-byte stores whose value reads
/// as a float NaN, with the writing pc. Paired with `MIRAI_SLOW_WRITES=all`, the first line is
/// where the poison is born rather than another copy of it.
fn nan_store(pc: u32, address: u32, bytes: &[u8]) {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    static SEEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let limit = *LIMIT.get_or_init(|| {
        std::env::var("MIRAI_TRACE_NAN")
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(20)
    });
    if limit == 0 {
        return;
    }
    let value = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    // exponent all ones, mantissa nonzero: the float is a NaN whatever its sign or payload
    if value & 0x7F80_0000 != 0x7F80_0000 || value & 0x007F_FFFF == 0 {
        return;
    }
    // A small negative integer has a NaN bit pattern too (0xFFFFFFFD is -3), so the default
    // filter only takes the words VFP itself produces: the default quiet NaN and its negated
    // twin. `MIRAI_TRACE_NAN_ANY=1` opens it up to every NaN payload.
    let any = std::env::var_os("MIRAI_TRACE_NAN_ANY").is_some();
    if !any && value != 0x7FC0_0000 && value != 0xFFC0_0000 {
        return;
    }
    let seen = SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if seen < limit {
        let quiet = value & 0x0040_0000 != 0;
        eprintln!(
            "nan_store: pc={pc:#010X} addr={address:#010X} value={value:#010X} {}",
            if quiet { "qNaN" } else { "sNaN" }
        );
    }
}

/// every float a store puts down. Finding the *first* NaN store says where the bad value is
/// born, which reading later copies of it never can.
fn slow_writes(name: &str) -> bool {
    static MODE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let mode = MODE.get_or_init(|| {
        std::env::var("MIRAI_SLOW_WRITES")
            .ok()
            .map(|text| text.trim().to_ascii_lowercase())
    });
    match mode.as_deref() {
        Some("all") => true,
        Some("heap") => name == "heap",
        _ => false,
    }
}

pub const PAGE_BITS: u32 = 12;
pub const PAGE_SIZE: usize = 1 << PAGE_BITS;
pub const PAGE_MASK: u32 = PAGE_SIZE as u32 - 1;
pub const PAGES: usize = 1 << (32 - PAGE_BITS);

/// One contiguous range of guest memory and the name it shows up as in reports.
pub struct Region {
    pub name: &'static str,
    pub base: u32,
    pub bytes: Box<[u8]>,
    pub writable: bool,
}

impl Region {
    pub fn end(&self) -> u32 {
        self.base.wrapping_add(self.bytes.len() as u32)
    }

    pub fn pages(&self) -> u32 {
        (self.bytes.len() / PAGE_SIZE) as u32
    }
}

/// What the callbacks saw that the fast path could not serve. Counts are permanent;
/// the address lists keep the first few so a report can point at the first offender.
#[derive(Default)]
pub struct MemoryStats {
    pub reads_unmapped: u64,
    pub writes_unmapped: u64,
    pub writes_readonly: u64,
    pub first_read_misses: Vec<(u32, u32)>,
    pub first_write_misses: Vec<(u32, u32)>,
    pub first_readonly_writes: Vec<(u32, u32)>,
}

const KEEP: usize = 8;

impl MemoryStats {
    fn keep(list: &mut Vec<(u32, u32)>, pc: u32, address: u32) {
        if list.len() < KEEP {
            list.push((pc, address));
        }
    }
}

pub struct Memory {
    regions: Vec<Region>,
    read_pages: Box<[*mut u8]>,
    write_pages: Box<[*mut u8]>,
    pub stats: MemoryStats,
}

impl Memory {
    pub fn new() -> Memory {
        init_probes();
        Memory {
            regions: Vec::new(),
            read_pages: vec![std::ptr::null_mut(); PAGES].into_boxed_slice(),
            write_pages: vec![std::ptr::null_mut(); PAGES].into_boxed_slice(),
            stats: MemoryStats::default(),
        }
    }

    /// Maps a range. Both ends must be page-aligned; the page tables are filled in as
    /// read-only (`writable == false`) or read-write.
    pub fn map(&mut self, name: &'static str, base: u32, bytes: Vec<u8>, writable: bool) {
        assert_eq!(base & PAGE_MASK, 0, "{name} must start on a page");
        assert_eq!(bytes.len() % PAGE_SIZE, 0, "{name} must be whole pages");
        let end = base.wrapping_add(bytes.len() as u32);
        if let Some(other) = self
            .regions
            .iter()
            .find(|region| base < region.end() && region.base < end)
        {
            panic!(
                "{name} at {base:#010X}..{end:#010X} overlaps {}",
                other.name
            );
        }
        let bytes = bytes.into_boxed_slice();
        let start = (base >> PAGE_BITS) as usize;
        let count = bytes.len() / PAGE_SIZE;
        let ptr = bytes.as_ptr();
        let traced = traced_window().filter(|(watch, size)| base < watch + size && *watch < end);
        let read_traced =
            read_traced_window().filter(|(watch, size)| base < watch + size && *watch < end);
        for page in 0..count {
            let at = start + page;
            // safe: the buffer is owned by this Memory and never moved afterwards
            let page_ptr = unsafe { ptr.add(page * PAGE_SIZE) as *mut u8 };
            let page_base = base + (page * PAGE_SIZE) as u32;
            let read_traced_page = read_traced.is_some_and(|(watch, size)| {
                page_base < watch + size && watch < page_base + PAGE_SIZE as u32
            });
            if !read_traced_page && !slow_reads(name) {
                self.read_pages[at] = page_ptr;
            }
            let traced_page = traced.is_some_and(|(watch, size)| {
                page_base < watch + size && watch < page_base + PAGE_SIZE as u32
            });
            // The voice slots (0x00807E94 + 4*i) hold the voice each engine channel
            // plays through. They change only when a sound starts or stops, so this page
            // is cheap to keep off the fast table and the store then names the slot.
            let voice_slot = std::env::var_os("MIRAI_NO_VOICE_HOOK").is_none()
                && std::env::var_os("MIRAI_SOUND_HOOKS").is_none_or(|value| value != "0")
                && base <= 0x0080_7E94
                && 0x0080_7E94 < end;
            if writable && !traced_page && !slow_writes(name) && !voice_slot {
                self.write_pages[at] = page_ptr;
            }
        }
        self.regions.push(Region {
            name,
            base,
            bytes,
            writable,
        });
        self.regions.sort_by_key(|region| region.base);
    }

    /// Takes an already-mapped range out of the fast read table, so every load there comes back
    /// through `read`. The input block is mapped long after `map` ran, which is why this cannot
    /// be done by the `MIRAI_TRACE_READ` window the way a fixed address can.
    pub fn slow_reads_at(&mut self, base: u32, len: u32) {
        let start = (base >> PAGE_BITS) as usize;
        let count = ((len + PAGE_MASK) >> PAGE_BITS) as usize;
        for page in start..(start + count).min(PAGES) {
            self.read_pages[page] = std::ptr::null_mut();
        }
    }

    /// The tables to hand to `Context`, plus the ranges for a report.
    pub fn tables(&self) -> (*const *mut u8, *const *mut u8) {
        (self.read_pages.as_ptr(), self.write_pages.as_ptr())
    }

    pub fn regions(&self) -> &[Region] {
        &self.regions
    }

    pub fn region_at(&self, address: u32) -> Option<&Region> {
        let after = self
            .regions
            .partition_point(|region| region.base <= address);
        if after == 0 {
            return None;
        }
        let region = &self.regions[after - 1];
        (((address - region.base) as usize) < region.bytes.len()).then_some(region)
    }

    /// Reads `out` from `address`. Bytes that are not mapped read as zero and are counted
    /// instead of faulting: the guest keeps running and the report says where it first
    /// walked off the map.
    pub fn read(&mut self, pc: u32, address: u32, out: &mut [u8]) {
        let mut missed = false;
        // The GPU hands out whole rows, so this copies the run a region covers instead of
        // looking the region up once per byte: a frame's worth of display transfers went from
        // milliseconds to microseconds with it.
        let mut done = 0usize;
        while done < out.len() {
            let at = address.wrapping_add(done as u32);
            let after = self.regions.partition_point(|region| region.base <= at);
            let mut run = 0usize;
            if after > 0 {
                let region = &self.regions[after - 1];
                let offset = (at - region.base) as usize;
                if offset < region.bytes.len() {
                    run = (region.bytes.len() - offset).min(out.len() - done);
                    out[done..done + run].copy_from_slice(&region.bytes[offset..offset + run]);
                }
            }
            if run == 0 {
                out[done] = 0;
                self.stats.reads_unmapped += 1;
                missed = true;
                done += 1;
            } else {
                done += run;
            }
        }
        if missed {
            MemoryStats::keep(&mut self.stats.first_read_misses, pc, address);
        }
        if let Some((watch, size)) = read_traced_window() {
            if address < watch + size && watch < address.wrapping_add(out.len() as u32) {
                let thread =
                    crate::kernel::RUNNING_THREAD.load(std::sync::atomic::Ordering::Relaxed);
                eprintln!(
                    "tread: [{address:#010X}] len={} = {:#010X} from pc={pc:#010X} thread={thread:#06X}",
                    out.len(),
                    out.iter().rev().fold(0u32, |value, byte| (value << 8) | *byte as u32)
                );
            }
        }
        let hid = HID_BASE.load(std::sync::atomic::Ordering::Relaxed);
        if hid != 0 && address >= hid && address < hid.wrapping_add(0x1000) && !out.is_empty() {
            HID_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // the touch half is 0xB8..0x108; a read that overlaps it is somebody looking at the
            // stylus, and the pc says who
            if address < hid + 0x108 && address + out.len() as u32 > hid + 0xB8 {
                let slot = ((pc >> 2) as usize) & (TOUCH_PC_SLOTS - 1);
                TOUCH_PC_COUNT[slot].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                TOUCH_PC_TAG[slot].store(pc, std::sync::atomic::Ordering::Relaxed);
                TOUCH_PC_THREAD[slot].store(
                    crate::kernel::RUNNING_THREAD.load(std::sync::atomic::Ordering::Relaxed),
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
            let frame = crate::kernel::FRAME.load(std::sync::atomic::Ordering::Relaxed);
            HID_LAST_FRAME.store(frame, std::sync::atomic::Ordering::Relaxed);
            let index = ((address - hid) >> 1) as usize;
            if index < HID_HALFWORDS {
                HID_OFF_COUNT[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let _ = HID_OFF_PC[index].compare_exchange(
                    0,
                    pc,
                    std::sync::atomic::Ordering::Relaxed,
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
            // The pad state word and the touch triple are what a menu reacts to. A read counts
            // as seeing them when its range covers the field, because the title is free to load
            // them as a halfword, a word, or as part of a larger structure.
            let thread = crate::kernel::RUNNING_THREAD.load(std::sync::atomic::Ordering::Relaxed);
            let field = |at: u32, len: usize| -> Option<u32> {
                let start = address;
                let end = address + out.len() as u32;
                if start <= hid + at && hid + at + len as u32 <= end {
                    let base = (hid + at - start) as usize;
                    Some(
                        out[base..base + len]
                            .iter()
                            .rev()
                            .fold(0u32, |v, byte| (v << 8) | *byte as u32),
                    )
                } else {
                    None
                }
            };
            for (at, len, last, label) in [
                (0x1C, 4, &HID_LAST_PAD, "pad"),
                (0xC0, 4, &HID_LAST_TOUCH, "touch at"),
                (0xC4, 4, &HID_LAST_TOUCH_VALID, "touch valid"),
            ] {
                if let Some(value) = field(at, len) {
                    if last.swap(value, std::sync::atomic::Ordering::Relaxed) != value {
                        eprintln!(
                            "hid: {label} {value:#010X} read at frame {frame} pc={pc:#010X} thread={thread:#06X}"
                        );
                    }
                }
            }
        }
        if let Some((lo, hi)) = read_pc_window() {
            if pc >= lo && pc < hi {
                let seen = READ_PC_SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let limit = read_pc_limit();
                if seen < limit {
                    let thread =
                        crate::kernel::RUNNING_THREAD.load(std::sync::atomic::Ordering::Relaxed);
                    let sample: Vec<u8> = out.iter().take(8).copied().collect();
                    eprintln!(
                        "rpc: pc={pc:#010X} [{address:#010X}] len={} bytes={:02X?} thread={thread:#06X}",
                        out.len(),
                        sample
                    );
                } else if seen == limit {
                    eprintln!(
                        "rpc: limit {limit} reached, further reads from this range are not printed"
                    );
                }
            }
        }
    }

    /// Writes `bytes` at `address`. Writes landing on an unmapped or read-only range are
    /// dropped and counted; nothing here can fault. Counts are per byte, the first-offender
    /// list keeps the access itself, so one bad store shows up once.
    pub fn write(&mut self, pc: u32, address: u32, bytes: &[u8]) {
        if PROBE_ON.load(std::sync::atomic::Ordering::Relaxed)
            && pc == PROBE_PC.load(std::sync::atomic::Ordering::Relaxed)
            && bytes.len() == 4
        {
            let value = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if let Ok(mut list) = PROBE_WRITES.lock() {
                match list.iter_mut().find(|(at, _, _)| *at == address) {
                    Some((_, last, count)) => {
                        *last = value;
                        *count += 1;
                    }
                    None => list.push((address, value, 1)),
                }
            }
        }
        let watched = write_watch()
            .filter(|watch| address <= *watch && (*watch - address) < bytes.len() as u32);
        if bytes.len() == 4 {
            nan_store(pc, address, bytes);
        }
        let mut unmapped = false;
        let mut readonly = false;
        // the same run-at-a-time copy `read` does: a memory fill or a display transfer writes
        // a whole buffer, and a region lookup per byte is what made that cost milliseconds
        let mut done = 0usize;
        while done < bytes.len() {
            let at = address.wrapping_add(done as u32);
            let after = self.regions.partition_point(|region| region.base <= at);
            let mut run = 0usize;
            if after > 0 {
                let region = &self.regions[after - 1];
                let offset = (at - region.base) as usize;
                if offset < region.bytes.len() {
                    if region.writable {
                        run = (region.bytes.len() - offset).min(bytes.len() - done);
                        // safe: the offset was checked against this region's own length
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                bytes.as_ptr().add(done),
                                region.bytes.as_ptr().add(offset).cast_mut(),
                                run,
                            )
                        };
                    } else {
                        self.stats.writes_readonly += 1;
                        readonly = true;
                        done += 1;
                        continue;
                    }
                }
            }
            if run == 0 {
                self.stats.writes_unmapped += 1;
                unmapped = true;
                done += 1;
            } else {
                done += run;
            }
        }
        if readonly {
            MemoryStats::keep(&mut self.stats.first_readonly_writes, pc, address);
        }
        if unmapped {
            MemoryStats::keep(&mut self.stats.first_write_misses, pc, address);
        }
        if let Some(watch) = watched {
            let mut word = [0u8; 4];
            for (i, byte) in word.iter_mut().enumerate() {
                *byte = self.borrow_byte(watch.wrapping_add(i as u32)).unwrap_or(0);
            }
            let thread = crate::kernel::RUNNING_THREAD.load(std::sync::atomic::Ordering::Relaxed);
            eprintln!(
                "wwrite: [{watch:#010X}] = {:#010X} from pc={pc:#010X} thread={thread:#06X}",
                u32::from_le_bytes(word)
            );
        }
    }

    fn borrow_byte(&self, address: u32) -> Option<u8> {
        let region = self.region_at(address)?;
        Some(region.bytes[(address - region.base) as usize])
    }

    /// Reads without touching the miss counters — for reports and tooling.
    pub fn peek(&self, address: u32, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        let mut done = 0usize;
        while done < len {
            let at = address.wrapping_add(done as u32);
            let after = self.regions.partition_point(|region| region.base <= at);
            let mut run = 0usize;
            if after > 0 {
                let region = &self.regions[after - 1];
                let offset = (at - region.base) as usize;
                if offset < region.bytes.len() {
                    run = (region.bytes.len() - offset).min(len - done);
                    out[done..done + run].copy_from_slice(&region.bytes[offset..offset + run]);
                }
            }
            done += run.max(1);
        }
        out
    }

    pub fn read_u8(&mut self, pc: u32, address: u32) -> u8 {
        let mut byte = [0u8; 1];
        self.read(pc, address, &mut byte);
        byte[0]
    }

    pub fn read_u16(&mut self, pc: u32, address: u32) -> u16 {
        let mut bytes = [0u8; 2];
        self.read(pc, address, &mut bytes);
        u16::from_le_bytes(bytes)
    }

    pub fn read_u32(&mut self, pc: u32, address: u32) -> u32 {
        let mut bytes = [0u8; 4];
        self.read(pc, address, &mut bytes);
        u32::from_le_bytes(bytes)
    }

    pub fn write_u8(&mut self, pc: u32, address: u32, value: u8) {
        self.write(pc, address, &[value]);
    }

    pub fn write_u16(&mut self, pc: u32, address: u32, value: u16) {
        self.write(pc, address, &value.to_le_bytes());
    }

    pub fn write_u32(&mut self, pc: u32, address: u32, value: u32) {
        self.write(pc, address, &value.to_le_bytes());
    }
}

impl Default for Memory {
    fn default() -> Self {
        Memory::new()
    }
}

// The page tables hold pointers into this same `Memory`'s regions. Moving the `Memory`
// moves the `Box`es, not the buffers they own, so the pointers stay valid on another
// thread; the guest is single-threaded anyway (one host thread runs the code).
unsafe impl Send for Memory {}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_page() -> Memory {
        let mut memory = Memory::new();
        memory.map(".text", 0x0010_0000, vec![0u8; PAGE_SIZE], false);
        memory.map(".data", 0x0040_0000, vec![0u8; PAGE_SIZE], true);
        memory
    }

    #[test]
    fn reads_and_writes_land_in_the_region() {
        let mut memory = one_page();
        memory.write_u32(0, 0x0040_0000, 0x1234_5678);
        assert_eq!(memory.read_u32(0, 0x0040_0000), 0x1234_5678);
        assert_eq!(&memory.peek(0x0040_0000, 4), &[0x78, 0x56, 0x34, 0x12]);
        assert_eq!(memory.stats.writes_unmapped, 0);
    }

    #[test]
    fn unmapped_reads_as_zero_and_says_so() {
        let mut memory = one_page();
        assert_eq!(memory.read_u32(0x1234, 0x0800_0000), 0);
        assert_eq!(memory.stats.reads_unmapped, 4);
        assert_eq!(memory.stats.first_read_misses, vec![(0x1234, 0x0800_0000)]);
    }

    #[test]
    fn writes_to_read_only_ranges_are_dropped() {
        let mut memory = one_page();
        memory.write_u32(0x99, 0x0010_0000, 0xDEAD_BEEF);
        assert_eq!(memory.read_u32(0, 0x0010_0000), 0);
        assert_eq!(memory.stats.writes_readonly, 4);
        assert_eq!(memory.stats.writes_unmapped, 0);
    }

    #[test]
    fn the_tables_point_at_the_region_itself() {
        let memory = one_page();
        let (read, write) = memory.tables();
        let data_page = unsafe { *read.add((0x0040_0000 >> PAGE_BITS) as usize) };
        assert!(!data_page.is_null());
        let text_write = unsafe { *write.add((0x0010_0000 >> PAGE_BITS) as usize) };
        assert!(text_write.is_null(), "read-only ranges get no write page");
    }
}
