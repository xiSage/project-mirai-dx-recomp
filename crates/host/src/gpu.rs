//! The GPU: the GSP command ring, the PICA200 command lists it carries, and the picture a
//! frame leaves in guest memory.
//!
//! The title never draws through the CPU: it queues a GX command in the GSP shared block and
//! asks `gsp::Gpu` 0x000C to run the queue, so the host has to drain that ring and hand each
//! command list to a PICA decoder. `zakuro-gpu` is that decoder; it reaches guest memory only
//! through `GpuMemory`, so the host supplies one adapter and nothing else.

use std::collections::BTreeMap;

use zakuro_gpu::format::ColorFormat;
use zakuro_gpu::registers::{
    REG_ATTRIBUTE_BASE, REG_ATTRIBUTE_FORMAT_HIGH, REG_ATTRIBUTE_FORMAT_LOW, REG_ATTRIBUTE_LOADER,
    REG_COLOR_BUFFER_ADDRESS, REG_DEPTH_BUFFER_ADDRESS, REG_FRAMEBUFFER_DIMENSIONS,
    REG_PRIMITIVE_CONFIG, REG_TEXTURE0_ADDRESS, REG_TEXTURE0_DIMENSIONS, REG_TEXTURE0_FORMAT,
    REG_TEXTURE_CONFIG, REG_VIEWPORT_HEIGHT, REG_VIEWPORT_WIDTH, REG_VIEWPORT_XY,
};
use zakuro_gpu::{DrawCall, GpuMemory, Renderer, SoftwareRenderer};

use crate::mem::Memory;

/// where the GX command ring starts inside the GSP shared block (3dbrew's GSP shared memory
/// layout: interrupt queues first, then one command ring per client)
pub const COMMAND_RING_BASE: u32 = 0x800;
/// commands a ring holds before it wraps
const RING_SLOTS: u32 = 15;
/// bytes one ring entry takes: a header word, then seven data words
const RING_ENTRY: u32 = 0x20;
/// data words that follow an entry's header
const RING_DATA: usize = 7;

/// the interrupts GSP relays to a client, by the number it writes into the queue
pub const INTERRUPT_PSC0: u8 = 0;
pub const INTERRUPT_PSC1: u8 = 1;
/// a buffer the display path reads or writes is ready
pub const INTERRUPT_PPF: u8 = 4;
/// a command list finished
pub const INTERRUPT_P3D: u8 = 5;
/// a DMA copy finished
pub const INTERRUPT_DMA: u8 = 6;

/// the GX commands a client queues, by the low byte of their header (3dbrew's GX command ids)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GxCommand {
    RequestDma,
    ProcessCommandList,
    MemoryFill,
    DisplayTransfer,
    TextureCopy,
    CacheFlush,
    Unknown(u8),
}

impl GxCommand {
    fn from_id(id: u8) -> GxCommand {
        match id {
            0x00 => GxCommand::RequestDma,
            0x01 => GxCommand::ProcessCommandList,
            0x02 => GxCommand::MemoryFill,
            0x03 => GxCommand::DisplayTransfer,
            0x04 => GxCommand::TextureCopy,
            0x05 => GxCommand::CacheFlush,
            other => GxCommand::Unknown(other),
        }
    }
}

/// one entry the title queued: the command and the words that follow its header
#[derive(Debug, Clone, Copy)]
pub struct RingEntry {
    pub command: GxCommand,
    pub data: [u32; RING_DATA],
}

/// Reads a client's command ring out of guest memory. The reader owns the index, so it moves
/// it before the command runs: a command that comes back through GSP sees a consistent ring.
pub fn next_ring_entry(memory: &mut Memory, ring: u32) -> Option<RingEntry> {
    let control = memory.read_u32(0, ring);
    let index = control & 0xFF;
    let count = (control >> 8) & 0xFF;
    if count == 0 {
        return None;
    }
    let entry = ring + 0x20 + (index % RING_SLOTS) * RING_ENTRY;
    let header = memory.read_u32(0, entry);
    let mut data = [0u32; RING_DATA];
    for (i, word) in data.iter_mut().enumerate() {
        *word = memory.read_u32(0, entry + 4 + (i as u32) * 4);
    }
    let next = (index + 1) % RING_SLOTS;
    memory.write_u32(0, ring, next | ((count - 1) << 8));
    Some(RingEntry {
        command: GxCommand::from_id((header & 0xFF) as u8),
        data,
    })
}

/// one screen's picture, upright RGBA
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// where the screen's framebuffer starts, so the report says which window the GPU drew into
    pub address: u32,
    pub rgba: Vec<u8>,
}

impl Picture {
    /// writes the picture as a PNG, the only way a headless run shows a frame
    pub fn save(&self, path: &std::path::Path) -> Result<(), String> {
        let file =
            std::fs::File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|error| format!("{}: {error}", path.display()))?;
        writer
            .write_image_data(&self.rgba)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(())
    }
}

/// What a draw ran with, for `MIRAI_GPU_DRAWS`: the counters alone say a title is drawing, not
/// what it asked the rasterizer to put on screen.
#[derive(Default)]
struct DrawReport {
    printed: u64,
    limit: u64,
    /// MIRAI_GPU_DRAWS_FROM=<frame>: stay quiet until this frame, so a probe can look at one
    /// screen instead of at the boot's first few hundred draws
    from: u64,
}

/// the guest memory the renderer's draw hook peeks through, so `MIRAI_VRAM_DRAWS` can say what
/// one draw actually changed. Set on every submission; the guest is single threaded, so nothing
/// else touches this memory while a command list runs.
static DRAW_MEMORY: std::sync::atomic::AtomicPtr<Memory> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// `MIRAI_GPU_READ_AT`: the one draw whose texture fetches are printed
fn gpu_read_target() -> Option<u64> {
    static TARGET: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *TARGET.get_or_init(|| {
        std::env::var("MIRAI_GPU_READ_AT")
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
    })
}

/// `MIRAI_REG_TRACE=<hex byte offset>`: every write that lands on one register, so a shade that
/// comes out NaN can be traced back to the value the title put in it
fn reg_trace_target() -> Option<u32> {
    static TARGET: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *TARGET.get_or_init(|| {
        std::env::var("MIRAI_REG_TRACE")
            .ok()
            .and_then(|text| u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok())
    })
}

/// `MIRAI_PATCH_REG=<index>:<hex from>:<hex to>[,<index>:<from>:<to>…]`: registers to hand the
/// renderer changed, so which value a shade depends on can be found by bisecting the register file
fn patch_rules() -> &'static [(usize, u32, u32)] {
    static RULES: std::sync::OnceLock<Vec<(usize, u32, u32)>> = std::sync::OnceLock::new();
    RULES.get_or_init(|| {
        let Ok(text) = std::env::var("MIRAI_PATCH_REG") else {
            return Vec::new();
        };
        let hex = |text: &str| u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok();
        text.split(',')
            .filter_map(|rule| {
                let parts: Vec<&str> = rule.split(':').collect();
                match parts.as_slice() {
                    [index, from, to] => Some((hex(index)? as usize, hex(from)?, hex(to)?)),
                    _ => None,
                }
            })
            .collect()
    })
}

/// the register file with every rule that matches applied, when any matched
fn patched(registers: &[u32]) -> Option<Vec<u32>> {
    let rules = patch_rules();
    if rules.is_empty() {
        return None;
    }
    let mut patched = registers.to_vec();
    let mut matched = false;
    for (index, from, to) in rules {
        if patched.get(*index).copied() == Some(*from) {
            patched[*index] = *to;
            matched = true;
        }
    }
    matched.then_some(patched)
}

/// how many draws have been handed to the renderer, for the same probe's numbering
static DRAW_INDEX: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// which command list is running, so a draw or a transfer can be placed against the others in
/// the frame: the renderer's draw hook runs inside a list, out of reach of the list counter
static LIST_INDEX: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// lists and draws handed to the renderer so far, so a dump can say what a screen's frame costs
pub static LISTS_DONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static DRAWS_DONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// how many more draws the dump command asked to have printed one by one: arming the report
/// from the command side is what lets a probe look at what one screen draws without guessing the
/// frame it starts on
pub static DRAWS_ARMED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl DrawReport {
    fn new() -> DrawReport {
        DrawReport {
            printed: 0,
            limit: std::env::var_os("MIRAI_GPU_DRAWS")
                .and_then(|text| text.to_string_lossy().parse::<u64>().ok())
                .unwrap_or(0),
            from: std::env::var_os("MIRAI_GPU_DRAWS_FROM")
                .and_then(|text| text.to_string_lossy().parse::<u64>().ok())
                .unwrap_or(0),
        }
    }
}

/// the tile of VRAM the title composites both screens into: 480×400 of RGBA8, which is what the
/// two display transfers take their input from
const COMPOSITE_BYTES: u32 = 480 * 400 * 4;

/// the 24-bit depth buffer the draws report as their target, at `VRAM_VADDR + 0x300000`
const DEPTH_OFFSET: u32 = 0x30_0000;
const DEPTH_BYTES: u32 = 400 * 480 * 3;

/// what the top screen's half of the composite held after the previous command list, so
/// `MIRAI_VRAM_RIGHT` can point at the list that changed it instead of at a colour value
static RIGHT_BEFORE: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());

/// `MIRAI_VRAM_LISTS=<dir>`: the composite as raw bytes after every command list, so which list
/// paints which part of it is read off pixels instead of inferred from the register stream
fn list_dump_directory() -> Option<std::path::PathBuf> {
    std::env::var_os("MIRAI_VRAM_LISTS").map(std::path::PathBuf::from)
}

/// the addresses `MIRAI_GPU_PEEK` names, as a comma-separated list of hex addresses: what the
/// command lists leave in guest memory, for a picture that comes out empty
fn watch_addresses() -> Option<Vec<u32>> {
    let text = std::env::var_os("MIRAI_GPU_PEEK")?;
    let list = text.to_string_lossy();
    let addresses: Vec<u32> = list
        .split(',')
        .filter_map(|word| u32::from_str_radix(word.trim().trim_start_matches("0x"), 16).ok())
        .collect();
    (!addresses.is_empty()).then_some(addresses)
}

/// the renderer the host hands the decoder: `zakuro-gpu`'s software one, plus the draw report
struct TracingRenderer {
    inner: SoftwareRenderer,
    report: DrawReport,
}

impl Renderer for TracingRenderer {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn draw(&mut self, call: DrawCall<'_>) {
        let seen = DRAW_INDEX.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        // `MIRAI_PATCH_REG=…`: hand the renderer registers changed, so the value a shade depends
        // on can be tried instead of argued about
        if let Some(patched) = patched(call.registers) {
            self.inner.draw(DrawCall {
                indexed: call.indexed,
                registers: &patched,
            });
            return;
        }
        // MIRAI_DRAW_DUMP=<index>[,<index>…]: the whole register file for named draws, so a draw
        // that paints can be told from one that does not by the registers alone
        if let Ok(text) = std::env::var("MIRAI_DRAW_DUMP") {
            let mut dump = false;
            for piece in text.split(',') {
                let piece = piece.trim();
                let (low, high) = match piece.split_once('-') {
                    Some((low, high)) => (low.parse::<u64>().ok(), high.parse::<u64>().ok()),
                    None => (piece.parse::<u64>().ok(), piece.parse::<u64>().ok()),
                };
                if let (Some(low), Some(high)) = (low, high) {
                    if (low..=high).contains(&seen) {
                        dump = true;
                    }
                }
            }
            if dump {
                eprintln!(
                    "registers of draw #{seen} ({} words):",
                    call.registers.len()
                );
                for (at, value) in call.registers.iter().enumerate() {
                    eprintln!("  r{at:03X} = {value:#010X}");
                }
            }
        }
        let armed = DRAWS_ARMED.load(std::sync::atomic::Ordering::Relaxed);
        let wanted = if armed > 0 {
            DRAWS_ARMED.store(armed - 1, std::sync::atomic::Ordering::Relaxed);
            true
        } else {
            self.report.printed < self.report.limit
                && crate::kernel::FRAME.load(std::sync::atomic::Ordering::Relaxed)
                    >= self.report.from
        };
        if wanted {
            self.report.printed += 1;
            let registers = call.registers;
            let texture = registers[REG_TEXTURE0_ADDRESS] << 3;
            eprintln!(
                "draw #{n} frame={f} list={l} indexed={} primitive={:#X} topology={} texture0={:#010X} format={:#X} config={:#X} dimensions={:#X} colour_buffer={:#010X} depth_buffer={:#010X}",
                call.indexed,
                registers[REG_PRIMITIVE_CONFIG],
                (registers[REG_PRIMITIVE_CONFIG] >> 8) & 0x3,
                texture,
                registers[REG_TEXTURE0_FORMAT],
                registers[REG_TEXTURE_CONFIG],
                registers[REG_TEXTURE0_DIMENSIONS],
                registers[REG_COLOR_BUFFER_ADDRESS] << 3,
                registers[REG_DEPTH_BUFFER_ADDRESS] << 3,
                n = self.report.printed,
                f = crate::kernel::FRAME.load(std::sync::atomic::Ordering::Relaxed),
                l = LIST_INDEX.load(std::sync::atomic::Ordering::Relaxed),
            );
            // which array the vertices come from and how the first two are laid out, so a draw can
            // be traced back to real numbers instead of guessed at
            let mut loaders = String::new();
            for i in 0..2 {
                let base = REG_ATTRIBUTE_LOADER + i * 3;
                let offset = registers[base] & 0x0FFF_FFFF;
                let stride = (registers[base + 2] >> 16) & 0xFF;
                let count = (registers[base + 2] >> 28) & 0xF;
                loaders.push_str(&format!(
                    " loader{i}=[offset {offset:#X} stride {stride} components {count}]"
                ));
            }
            eprintln!(
                "  attributes base={:#010X} formats={:#X}/{:#X}{loaders}",
                (registers[REG_ATTRIBUTE_BASE] as u64) << 3,
                registers[REG_ATTRIBUTE_FORMAT_LOW],
                registers[REG_ATTRIBUTE_FORMAT_HIGH],
            );
        }
        if std::env::var_os("MIRAI_VRAM_DRAWS").is_some() {
            // what this draw changes, sampled either side of the one draw: a snapshot a list later
            // would miss it, because the other thread clears the same buffer in between and the
            // white it writes can hide a frame that painted and was wiped
            let from: u64 = std::env::var("MIRAI_DRAWS_FROM")
                .ok()
                .and_then(|text| text.parse().ok())
                .unwrap_or(0);
            let pointer = DRAW_MEMORY.load(std::sync::atomic::Ordering::Relaxed);
            if seen < from || pointer.is_null() {
                self.inner.draw(call);
                return;
            }
            // safe by construction: the host sets this to the memory it is running the list
            // against, and a command list finishes before that borrow ends
            let memory = unsafe { &*pointer };
            let registers = call.registers;
            let indexed = call.indexed;
            let before = memory.peek(crate::layout::VRAM_VADDR, COMPOSITE_BYTES as usize);
            let depth_before = memory.peek(
                crate::layout::VRAM_VADDR + DEPTH_OFFSET,
                DEPTH_BYTES as usize,
            );
            self.inner.draw(call);
            let now = memory.peek(crate::layout::VRAM_VADDR, COMPOSITE_BYTES as usize);
            let depth = memory.peek(
                crate::layout::VRAM_VADDR + DEPTH_OFFSET,
                DEPTH_BYTES as usize,
            );
            let depth_changed = depth
                .chunks(4)
                .zip(depth_before.chunks(4))
                .filter(|(now, was)| now != was)
                .count();
            let mut changed = 0u32;
            let mut right = 0u32;
            let mut top = 0u32;
            let mut bounds: Option<(u32, u32, u32, u32)> = None;
            // the transfer that hands this buffer to the top screen declares its source as
            // 400 wide and 480 tall, so tiles are counted on that geometry: 50 across, 60
            // down, and the first 30 tile rows are the top screen
            for tile in 0..(COMPOSITE_BYTES as usize / 256) {
                let base = tile * 256;
                let mut tile_changed = 0u32;
                for word in 0..64 {
                    let at = base + word * 4;
                    if now[at..at + 4] != before[at..at + 4] {
                        tile_changed += 1;
                    }
                }
                if tile_changed > 0 {
                    changed += tile_changed;
                    if tile % 50 >= 25 {
                        right += tile_changed;
                    }
                    if tile / 50 < 30 {
                        top += tile_changed;
                    }
                    let (x, y) = (((tile % 50) * 8) as u32, ((tile / 50) * 8) as u32);
                    bounds = Some(match bounds {
                        Some((x0, y0, x1, y1)) => {
                            (x0.min(x), y0.min(y), x1.max(x + 8), y1.max(y + 8))
                        }
                        None => (x, y, x + 8, y + 8),
                    });
                }
            }
            let (x0, y0, x1, y1) = bounds.unwrap_or((0, 0, 0, 0));
            let atlas = (registers[REG_ATTRIBUTE_BASE] as u64) << 3;
            let vertices: Vec<String> = memory
                .peek(atlas as u32, 96)
                .chunks(16)
                .map(|vertex| {
                    vertex
                        .chunks(4)
                        .map(|word| format!("{:08X}", u32::from_le_bytes(word.try_into().unwrap())))
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .collect();
            eprintln!(
                "draw #{} at list {}: changed {changed} pixels ({top} on the top screen, {right} on its right half) and {depth_changed} depth words box=({x0},{y0})-({x1},{y1}) | indexed={} texture0={:#010X} format={:#X} primitive={:#X} viewport={:#X}/{:#X} xy={:#X} dimensions={:#X} attr={atlas:#010X} vtx=[{}]",
                seen,
                LIST_INDEX.load(std::sync::atomic::Ordering::Relaxed),
                indexed,
                registers[REG_TEXTURE0_ADDRESS] << 3,
                registers[REG_TEXTURE0_FORMAT],
                registers[REG_PRIMITIVE_CONFIG],
                registers[REG_VIEWPORT_WIDTH],
                registers[REG_VIEWPORT_HEIGHT],
                registers[REG_VIEWPORT_XY],
                registers[REG_FRAMEBUFFER_DIMENSIONS],
                vertices.join(" | ")
            );
            return;
        }
        self.inner.draw(call);
    }
}

/// the GPU as the rest of the host sees it: a decoder, the counters the report prints, and
/// the way back out to a framebuffer the guest wrote
pub struct Gpu {
    capture_transfers: u8,
    core: zakuro_gpu::Gpu,
    renderer: TracingRenderer,
    /// command lists walked so far
    pub command_lists: u64,
    /// GX commands drained off the ring, by their name
    pub commands: BTreeMap<String, u64>,
    /// framebuffer swaps set so far, for the report's first-frame line
    pub buffer_swaps: u64,
    /// register writes that landed outside the window GSP lets a client touch
    pub rejected_registers: u64,
}

impl Default for Gpu {
    fn default() -> Self {
        Gpu::new()
    }
}

impl Gpu {
    pub fn new() -> Gpu {
        let core = zakuro_gpu::Gpu::new();
        Gpu {
            capture_transfers: 0,
            core,
            renderer: TracingRenderer {
                inner: SoftwareRenderer::default(),
                report: DrawReport::new(),
            },
            command_lists: 0,
            commands: BTreeMap::new(),
            buffer_swaps: 0,
            rejected_registers: 0,
        }
    }

    pub fn arm_photo_capture(&mut self) {
        // Cover both screens and the delay between input polling and the shutter.
        self.capture_transfers = 32;
    }

    fn count(&mut self, command: &str) {
        *self.commands.entry(command.to_owned()).or_default() += 1;
    }

    pub fn write_external(&mut self, offset: u32, value: u32) {
        self.core.write_external(offset, value);
    }

    /// gsp::Gpu WriteHWRegs: only the register window a client may touch, and never more than
    /// 0x80 bytes at a time
    pub fn write_registers(
        &mut self,
        memory: &mut Memory,
        offset: u32,
        size: u32,
        source: u32,
        mask: Option<u32>,
    ) {
        if offset >= 0x42_0000 || size > 0x80 {
            self.rejected_registers += 1;
            return;
        }
        for i in 0..size / 4 {
            let value = memory.read_u32(0, source + i * 4);
            let register = offset + i * 4;
            if let Some(wanted) = reg_trace_target() {
                if register == wanted {
                    eprintln!(
                        "reg write {register:#06X} = {value:#010X} masked={} mask={:#010X} at list {} draws {} thread={:#06X}",
                        mask.is_some(),
                        mask.map(|mask| memory.read_u32(0, mask + i * 4)).unwrap_or(0),
                        self.command_lists,
                        self.core.draw_calls,
                        crate::kernel::RUNNING_THREAD.load(std::sync::atomic::Ordering::Relaxed),
                    );
                }
            }
            match mask {
                Some(mask) => {
                    let mask = memory.read_u32(0, mask + i * 4);
                    let old = self.core.read_external(register);
                    self.core
                        .write_external(register, (old & !mask) | (value & mask));
                }
                None => self.core.write_external(register, value),
            }
        }
    }

    pub fn read_registers(
        &mut self,
        memory: &mut Memory,
        offset: u32,
        size: u32,
        destination: u32,
    ) {
        for i in 0..size / 4 {
            let value = self.core.read_external(offset + i * 4);
            memory.write_u32(0, destination + i * 4, value);
        }
    }

    /// gsp::Gpu SetBufferSwap, and the same state a WriteHWRegs can set
    pub fn set_framebuffer(
        &mut self,
        screen: u32,
        active: u32,
        left: u32,
        right: u32,
        stride: u32,
        format: u32,
    ) {
        self.buffer_swaps += 1;
        self.core
            .set_framebuffer(screen, active, left, right, stride, format);
    }

    pub fn memory_fill(
        &mut self,
        memory: &mut Memory,
        start: u32,
        end: u32,
        value: u32,
        width: u32,
    ) {
        if std::env::var_os("MIRAI_GPU_FILL").is_some() {
            eprintln!(
                "fill {start:#010X}..{end:#010X} = {value:#010X} width={width} at list {} draws {} thread={:#06X}",
                self.command_lists,
                self.core.draw_calls,
                crate::kernel::RUNNING_THREAD.load(std::sync::atomic::Ordering::Relaxed)
            );
        }
        let mut guest = Guest { memory };
        self.core.memory_fill(&mut guest, start, end, value, width);
        self.count("MemoryFill");
    }

    pub fn display_transfer(
        &mut self,
        memory: &mut Memory,
        input: u32,
        output: u32,
        input_dimensions: u32,
        output_dimensions: u32,
        flags: u32,
    ) {
        if std::env::var_os("MIRAI_TRANSFERS").is_some() {
            // every distinct copy the title asks for, printed once: which buffers the two screens
            // are fed from, and whether a screen gets its content from somewhere other than the
            // composite the draws write into
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEEN: std::sync::Mutex<Option<std::collections::HashSet<(u32, u32, u32)>>> =
                std::sync::Mutex::new(None);
            static COUNT: AtomicU64 = AtomicU64::new(0);
            let index = COUNT.fetch_add(1, Ordering::Relaxed);
            let mut seen = SEEN.lock().unwrap_or_else(|error| error.into_inner());
            let set = seen.get_or_insert_with(std::collections::HashSet::new);
            if set.insert((input, output, flags)) {
                eprintln!(
                    "transfer #{index} at list {} draws {} thread {:#06X}: {input:#010X} -> {output:#010X} in={input_dimensions:#010X} out={output_dimensions:#010X} flags={flags:#010X}",
                    self.command_lists,
                    self.core.draw_calls,
                    crate::kernel::RUNNING_THREAD.load(std::sync::atomic::Ordering::Relaxed)
                );
            }
        }
        if let Some(directory) = std::env::var_os("MIRAI_VRAM_TOP") {
            // what the top screen is handed, sampled at the transfer: the top buffer goes out
            // before the bottom screen's list clears the staging buffer it shares, so a sample
            // taken when a list finishes cannot tell "never drawn" from "drawn, then cleared".
            // The source is one plain screen-sized buffer, so the census runs over the geometry
            // the transfer itself declares rather than over a guessed composite layout.
            if output == 0x2016_3570 {
                use std::sync::atomic::{AtomicU64, Ordering};
                static COUNT: AtomicU64 = AtomicU64::new(0);
                let index = COUNT.fetch_add(1, Ordering::Relaxed);
                let width = (input_dimensions >> 16) & 0xFFFF;
                let height = input_dimensions & 0xFFFF;
                let pixels = (width * height) as usize;
                let bytes = memory.peek(window_for(input), pixels * 4);
                if pixels > 0 && bytes.len() == pixels * 4 {
                    let mut colours: std::collections::HashMap<u32, usize> =
                        std::collections::HashMap::new();
                    for pixel in bytes.chunks(4) {
                        *colours
                            .entry(u32::from_le_bytes(pixel.try_into().unwrap()))
                            .or_default() += 1;
                    }
                    let mut ranked: Vec<(u32, usize)> = colours.into_iter().collect();
                    ranked.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
                    let head: Vec<String> = ranked
                        .iter()
                        .take(3)
                        .map(|(value, count)| format!("{value:#010X}x{count}"))
                        .collect();
                    eprintln!(
                        "top src #{index} at list {} draws {}: {width}x{height} colours={} [{}]",
                        self.command_lists,
                        self.core.draw_calls,
                        ranked.len(),
                        head.join(" ")
                    );
                    if ranked.len() > 2 && index < 400 {
                        let path =
                            std::path::Path::new(&directory).join(format!("src-{index:04}.raw"));
                        if let Err(error) = std::fs::write(&path, &bytes) {
                            eprintln!("top src: {}: {error}", path.display());
                        }
                    }
                }
            }
        }
        if std::env::var_os("MIRAI_GPU_FILL").is_some() {
            // what the source holds before the copy, so a screen that stays one colour can be
            // blamed on the title leaving it that colour or on this host copying the wrong bytes
            let sample = memory.peek(window_for(input), 0x400);
            let mut colours: std::collections::HashMap<u32, usize> =
                std::collections::HashMap::new();
            for pixel in sample.chunks(4) {
                if pixel.len() == 4 {
                    *colours
                        .entry(u32::from_le_bytes(pixel.try_into().unwrap()))
                        .or_default() += 1;
                }
            }
            let mut ranked: Vec<_> = colours.into_iter().collect();
            ranked.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
            let head: Vec<String> = ranked
                .iter()
                .take(3)
                .map(|(colour, count)| format!("{colour:#010X}x{count}"))
                .collect();
            eprintln!(
                "transfer {input:#010X} -> {output:#010X} in={input_dimensions:#010X} out={output_dimensions:#010X} flags={flags:#010X} thread={:#06X} at list {} source [{}]",
                crate::kernel::RUNNING_THREAD.load(std::sync::atomic::Ordering::Relaxed),
                self.command_lists,
                head.join(" "),
            );
        }
        let mut guest = Guest { memory };
        self.core.display_transfer(
            &mut guest,
            input,
            output,
            input_dimensions,
            output_dimensions,
            flags,
        );
        // the host GPU keeps a transfer's output in the surface it made, and guest memory only
        // gets it back when something asks. The screen buffers are such outputs, and the title
        // reads them back for its own picture capture, so bring them down as the transfer lands,
        // the way they sit in memory on the console.
        let pixels = (output_dimensions & 0xFFFF).saturating_mul(output_dimensions >> 16);
        let span = pixels.saturating_mul(4);
        let output_end = output.saturating_add(span);
        let scans_out = self.capture_transfers != 0
            && self.core.framebuffers.iter().any(|config| {
                [config.address_left(), config.address_right()]
                    .into_iter()
                    .any(|screen| {
                        screen != 0 && output < screen.saturating_add(span) && screen < output_end
                    })
            });
        if scans_out && span != 0 {
            self.capture_transfers -= 1;
            self.core.sync_memory(&mut guest, output, span);
        }
        if std::env::var_os("MIRAI_GPU_FILL").is_some() {
            // what the copy left behind: a screen that stays one colour through every transfer is
            // either this copy writing nothing or the source never holding anything else
            let landed = memory.peek(window_for(output), 16);
            let head: Vec<String> = landed
                .chunks(4)
                .map(|word| format!("{word:02X?}"))
                .collect();
            eprintln!("transfer landed [{}]", head.join(" "));
        }
        if std::env::var_os("MIRAI_VRAM_TOP").is_some() {
            // the copy that feeds the screen the LCD is pointed at right now: the census runs on
            // both sides, so a source holding a picture and a destination holding one colour says
            // the copy is what loses it, and both holding one colour says the title never drew
            let lcd_top = self
                .core
                .framebuffers
                .first()
                .map(|config| config.address_left())
                .unwrap_or(0);
            if output == lcd_top && lcd_top != 0 {
                use std::sync::atomic::{AtomicU64, Ordering};
                static SEEN: AtomicU64 = AtomicU64::new(0);
                let index = SEEN.fetch_add(1, Ordering::Relaxed);
                let census = |memory: &Memory, address: u32, pixels: usize| {
                    let bytes = memory.peek(window_for(address), pixels * 4);
                    let mut colours: std::collections::HashMap<u32, usize> =
                        std::collections::HashMap::new();
                    if bytes.len() == pixels * 4 {
                        for pixel in bytes.chunks(4) {
                            *colours
                                .entry(u32::from_le_bytes(pixel.try_into().unwrap()))
                                .or_default() += 1;
                        }
                    }
                    let mut ranked: Vec<(u32, usize)> = colours.into_iter().collect();
                    ranked.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
                    let head: Vec<String> = ranked
                        .iter()
                        .take(3)
                        .map(|(value, count)| format!("{value:#010X}x{count}"))
                        .collect();
                    format!("{} [{}]", ranked.len(), head.join(" "))
                };
                let source_pixels =
                    ((input_dimensions >> 16) * (input_dimensions & 0xFFFF)) as usize;
                let from = census(memory, input, source_pixels);
                let into = census(memory, output, 400 * 240);
                eprintln!(
                    "xfer #{index}: {input:#010X} -> {output:#010X} flags={flags:#010X} src colours={from} dst colours={into}"
                );
            }
        }
        self.count("DisplayTransfer");
    }

    pub fn texture_copy(
        &mut self,
        memory: &mut Memory,
        input: u32,
        output: u32,
        size: u32,
        input_gap: u32,
        output_gap: u32,
    ) {
        let mut guest = Guest { memory };
        self.core
            .texture_copy(&mut guest, input, output, size, input_gap, output_gap);
        self.count("TextureCopy");
    }

    /// runs one PICA200 command list, the payload behind a ProcessCommandList
    pub fn submit_command_list(&mut self, memory: &mut Memory, address: u32, size: u32) {
        if size == 0 {
            return;
        }
        self.command_lists += 1;
        LISTS_DONE.store(self.command_lists, std::sync::atomic::Ordering::Relaxed);
        DRAWS_DONE.store(self.core.draw_calls, std::sync::atomic::Ordering::Relaxed);
        LIST_INDEX.store(self.command_lists, std::sync::atomic::Ordering::Relaxed);
        if std::env::var_os("MIRAI_LISTS").is_some() {
            // every distinct list the title submits, once: a pass that stops being submitted is
            // visible here even when nothing inside it changes
            use std::sync::Mutex;
            static SEEN: Mutex<Option<std::collections::HashSet<(u32, u32)>>> = Mutex::new(None);
            let mut seen = SEEN.lock().unwrap_or_else(|error| error.into_inner());
            let set = seen.get_or_insert_with(std::collections::HashSet::new);
            if set.insert((address, size)) {
                eprintln!("list #{} {address:#010X} {size:#X}", self.command_lists);
            }
        }
        if let Some(path) = std::env::var_os("MIRAI_GX_DUMP") {
            let from: u64 = std::env::var("MIRAI_GX_FROM_LIST")
                .ok()
                .and_then(|text| text.parse().ok())
                .unwrap_or(0);
            let to: u64 = std::env::var("MIRAI_GX_TO_LIST")
                .ok()
                .and_then(|text| text.parse().ok())
                .unwrap_or(u64::MAX);
            if !(from..=to).contains(&self.command_lists) {
                let mut guest = Guest { memory };
                DRAW_MEMORY.store(
                    guest.memory as *mut Memory,
                    std::sync::atomic::Ordering::Relaxed,
                );
                self.core
                    .process_command_list(&mut guest, &mut self.renderer, address, size);
                self.count("ProcessCommandList");
                return;
            }
            // the list itself, word for word: the register writes inside it are the only
            // record of what the title asked the rasterizer for
            use std::io::Write;
            let mut text = format!("list {address:#010X} {size:#X}\n");
            let bytes = memory.peek(address, size as usize);
            for (index, word) in bytes.as_chunks::<4>().0.iter().enumerate() {
                text.push_str(&format!(
                    "{:08X} ",
                    u32::from_le_bytes([word[0], word[1], word[2], word[3]])
                ));
                if index % 8 == 7 {
                    text.push('\n');
                }
            }
            text.push('\n');
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = file.write_all(text.as_bytes());
            }
        }
        let mut guest = Guest { memory };
        DRAW_MEMORY.store(
            guest.memory as *mut Memory,
            std::sync::atomic::Ordering::Relaxed,
        );
        self.core
            .process_command_list(&mut guest, &mut self.renderer, address, size);
        self.count("ProcessCommandList");
        if std::env::var_os("MIRAI_VRAM_SAMPLE").is_some()
            && crate::kernel::FRAME.load(std::sync::atomic::Ordering::Relaxed)
                >= std::env::var_os("MIRAI_VRAM_SAMPLE_FROM")
                    .and_then(|text| text.to_string_lossy().parse::<u64>().ok())
                    .unwrap_or(0)
        {
            // one letter per twenty rows down the middle of the composite the title builds at
            // Vram's base: which list paints which band stands out, and the top screen's rows are
            // the first twelve of them
            let mut profile = String::new();
            for y in (0..480u32).step_by(20) {
                let at = crate::layout::VRAM_VADDR + (y * 400 + 200) * 4;
                let bytes = memory.peek(at, 4);
                profile.push(
                    match u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) {
                        0xFFFF_FFFF => 'W',
                        0x0000_00FF => 'K',
                        _ => 'c',
                    },
                );
            }
            // the top screen's own rows, counted: the transfer out of this buffer declares the
            // source as 400 wide and 480 tall, so rows 0..239 are the top screen and the rest is
            // the bottom. A count that is zero at the end of a list says the list left the top
            // screen blank, whether it drew nothing or drew and then cleared
            let mut drawn = 0u32;
            let mut bounds: Option<(u32, u32, u32, u32)> = None;
            for y in 0..240u32 {
                let row = memory.peek(crate::layout::VRAM_VADDR + y * 400 * 4, 400 * 4);
                for (x, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
                    if u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]]) != 0xFFFF_FFFF {
                        drawn += 1;
                        let at = (x as u32, y);
                        bounds = Some(match bounds {
                            Some((x0, y0, x1, y1)) => {
                                (x0.min(at.0), y0.min(at.1), x1.max(at.0), y1.max(at.1))
                            }
                            None => (at.0, at.1, at.0, at.1),
                        });
                    }
                }
            }
            let (x0, y0, x1, y1) = bounds.unwrap_or((0, 0, 0, 0));
            println!(
                "list {address:#010X} {size:#X} {profile} top={drawn} box=({x0},{y0})-({x1},{y1}) thread={:#06X} draws={}",
                crate::kernel::RUNNING_THREAD.load(std::sync::atomic::Ordering::Relaxed),
                self.core.draw_calls
            );
        }
        if let Some(dir) = list_dump_directory() {
            // the composite after every list, so which list paints which half of it is a fact
            // read off pixels rather than inferred from the register stream
            let count = std::env::var_os("MIRAI_VRAM_LISTS_COUNT")
                .and_then(|text| text.to_string_lossy().parse::<u64>().ok())
                .unwrap_or(48);
            // one list's address, so the dump lands after the pass that matters instead of on
            // the first few lists of a 5000-list run
            let only = std::env::var("MIRAI_VRAM_LISTS_MATCH")
                .ok()
                .and_then(|text| {
                    u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
                });
            // and a first list number, so the matching pass is the one after the title has
            // started drawing instead of its first empty frames
            let from = std::env::var_os("MIRAI_VRAM_LISTS_FROM")
                .and_then(|text| text.to_string_lossy().parse::<u64>().ok())
                .unwrap_or(0);
            static DUMPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let taken = DUMPS.load(std::sync::atomic::Ordering::Relaxed);
            if taken < count
                && self.command_lists >= from
                && only.is_none_or(|wanted| wanted == address)
            {
                if let Err(message) = std::fs::create_dir_all(&dir) {
                    eprintln!("list dump: {}: {message}", dir.display());
                }
                let bytes = memory.peek(crate::layout::VRAM_VADDR, COMPOSITE_BYTES as usize);
                let path = dir.join(format!("{:04}-{:#010X}.raw", self.command_lists, address));
                if let Err(error) = std::fs::write(&path, &bytes) {
                    eprintln!("list dump: {}: {error}", path.display());
                }
                DUMPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        if std::env::var_os("MIRAI_VRAM_RIGHT").is_some() {
            // the top screen's half of the composite, compared with what the previous list left:
            // a difference is the only reliable sign of drawing, since the clear colour of the
            // boot screen is white and a white-on-white draw leaves no trace in the values alone
            let bytes = memory.peek(crate::layout::VRAM_VADDR, COMPOSITE_BYTES as usize);
            let mut before = RIGHT_BEFORE
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if before.len() != bytes.len() {
                before.resize(bytes.len(), 0);
            }
            let mut changed = 0u32;
            let mut first = None;
            // tiles are 8x8 pixels of four bytes each, so one tile is 256 bytes and the right
            // half starts at tile column 30
            const TILE_BYTES: usize = 8 * 8 * 4;
            for tile_y in 0..50u32 {
                for tile_x in 30..60u32 {
                    let base = ((tile_y * 60 + tile_x) as usize) * TILE_BYTES;
                    for word in 0..16usize {
                        let at = base + word * 4;
                        let now = &bytes[at..at + 4];
                        if now != &before[at..at + 4] {
                            changed += 1;
                            if first.is_none() {
                                first = Some((
                                    u32::from_le_bytes([now[0], now[1], now[2], now[3]]),
                                    tile_x,
                                    tile_y,
                                    word,
                                ));
                            }
                        }
                    }
                }
            }
            before.copy_from_slice(&bytes);
            match first {
                Some((value, tile_x, tile_y, word)) => println!(
                    "right list {:04} {:#010X}: changed={changed} first={value:#010X} at ({},{})",
                    self.command_lists,
                    address,
                    tile_x * 8 + (word as u32 % 2) * 4,
                    tile_y * 8 + word as u32 / 2
                ),
                None => println!(
                    "right list {:04} {:#010X}: changed=0",
                    self.command_lists, address
                ),
            }
        }
        if let Some(addresses) = watch_addresses() {
            // what the sampler will find: the draw trace says where a texture lives, and a
            // window of zeros there makes every texel white or black no matter the draw
            if self.command_lists <= 40 {
                for address in addresses {
                    let bytes = memory.peek(address, 64);
                    let lit = bytes.iter().filter(|byte| **byte != 0).count();
                    eprintln!(
                        "peek {address:#010X}: {lit} of {} bytes non-zero, first {:02X?}",
                        bytes.len(),
                        &bytes[..bytes.len().min(16)]
                    );
                }
            }
        }
    }

    /// Draws on the host's GPU: on the device the window made when there is one, so the screens
    /// stay where they were drawn and the window shows them without a copy, on a device of its
    /// own otherwise. `MIRAI_GPU=software` keeps the software rasterizer, for differential
    /// comparison only.
    #[cfg(feature = "vulkan")]
    pub fn enable_host_gpu(&mut self, device: Option<std::sync::Arc<zakuro_gpu::SharedDevice>>) {
        if std::env::var("MIRAI_GPU").is_ok_and(|value| value == "software") {
            return;
        }
        let scale = std::env::var("MIRAI_RENDER_SCALE")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(1)
            .clamp(1, 8);
        match self.core.enable_hardware_renderer(scale, device, None) {
            Ok(name) => eprintln!("gpu: drawing on the host's GPU — {name}"),
            Err(why) => {
                eprintln!("gpu: the host's GPU is out of reach, drawing in software — {why}")
            }
        }
    }

    /// the screen's buffer as the GPU holds it, when the GPU still holds that picture
    ///
    /// The LCD controller reads a buffer as rows as tall as the screen and turns it upright for
    /// the display, so a screen's picture has its rows where a plain buffer has its columns.
    /// This follows `zakuro-core`'s own frontend presenter path.
    fn screen_ref(&mut self, memory: &Memory, screen: usize) -> Option<zakuro_gpu::ScreenRef> {
        let config = self.core.framebuffers.get(screen)?;
        let address = config.address_left();
        let (width, height) = match screen {
            0 => (400u32, 240u32),
            _ => (320, 240),
        };
        let format = config.color_format();
        let bytes_per_pixel = format.bytes_per_pixel() as u32;
        // the stride counts bytes and defaults to the screen's height's worth, not its width's
        let stride_bytes = if config.stride == 0 {
            height * bytes_per_pixel
        } else {
            config.stride
        };
        if address == 0
            || stride_bytes % bytes_per_pixel != 0
            || stride_bytes < height * bytes_per_pixel
        {
            if std::env::var_os("MIRAI_GPU_DEBUG").is_some() {
                eprintln!(
                    "screen {screen}: no usable scanout at {address:#010X} stride {stride_bytes} for {width}x{height} {format:?}"
                );
            }
            return None;
        }
        // what the controller reads: one row of the buffer per column of the screen
        let length = (width * stride_bytes) as usize;
        let bytes = memory.peek(window_for(address), length);
        if bytes.len() < length {
            if std::env::var_os("MIRAI_GPU_DEBUG").is_some() {
                eprintln!(
                    "screen {screen}: only {} of {length} bytes readable at {address:#010X}",
                    bytes.len()
                );
            }
            return None;
        }
        let image = self.core.scaled_screen(
            address,
            (height, width),
            stride_bytes / bytes_per_pixel,
            format,
            &bytes,
        );
        if image.is_none() && std::env::var_os("MIRAI_GPU_DEBUG").is_some() {
            eprintln!(
                "screen {screen}: the GPU holds no image of {address:#010X} {width}x{height} stride {stride_bytes} {format:?}"
            );
        }
        image
    }

    /// the image the host's GPU holds of a screen, so a window can show it without a copy
    pub fn screen_image(
        &mut self,
        memory: &Memory,
        screen: usize,
    ) -> Option<zakuro_gpu::backend::GpuScreen> {
        let screen = self.screen_ref(memory, screen)?;
        self.core.screen_image(screen)
    }

    /// the picture a screen holds now, taken off the GPU when it drew the frame and kept it,
    /// which is where a drawing on the host's GPU leaves it
    fn picture_from_gpu(&mut self, memory: &Memory, screen: usize) -> Option<Picture> {
        let config = self.core.framebuffers.get(screen)?;
        let address = config.address_left();
        let (width, height) = match screen {
            0 => (400u32, 240u32),
            _ => (320, 240),
        };
        let screen = self.screen_ref(memory, screen)?;
        // Direct presentation keeps the pictures on the host's GPU and reads none back for the
        // host, so the readable copy is the upright image the presenter itself shows: that is
        // what `MIRAI_SNAPSHOT` has to save in a window drawing straight from the GPU.
        let (rgba, scale) = if self.core.shows_directly() {
            self.core.upright_picture(screen, false)?
        } else {
            self.core.scaled_picture(screen)?
        };
        Some(Picture {
            width: width * scale,
            height: height * scale,
            address,
            rgba: (*rgba).clone(),
        })
    }

    /// the picture a screen holds now, from the GPU or from memory: a run that draws on the
    /// host's GPU leaves the pixels there, so reading memory alone would show a blank screen
    pub fn picture_anywhere(&mut self, memory: &Memory, screen: usize) -> Option<Picture> {
        match self.picture_from_gpu(memory, screen) {
            Some(picture) => Some(picture),
            None => self.picture(memory, screen),
        }
    }

    /// the picture a screen's framebuffer holds now, upright RGBA, for saving it as an image
    pub fn picture(&self, memory: &Memory, screen: usize) -> Option<Picture> {
        let config = self.core.framebuffers.get(screen)?;
        let address = config.address_left();
        if address == 0 {
            return None;
        }
        let (width, height) = match screen {
            0 => (400u32, 240u32),
            _ => (320, 240),
        };
        let format = config.color_format();
        let bytes_per_pixel = format.bytes_per_pixel() as u32;
        // the stride register counts bytes, not pixels: a portrait framebuffer (the title turns
        // the boot screen a quarter turn) sets it to 240 pixels' worth and expects the display
        // to turn it back, so a stride below the screen width means rows are the screen's height
        let stride_bytes = if config.stride != 0 {
            config.stride
        } else {
            width * bytes_per_pixel
        };
        let stride = stride_bytes / bytes_per_pixel;
        let portrait = stride < width;
        let buffer_height = if portrait { width } else { height };
        if std::env::var_os("MIRAI_LCD").is_some() {
            eprintln!(
                "screen {screen}: active {} address {address:#010X} stride {stride_bytes} format {format:?} portrait {portrait} buffer {stride}x{buffer_height} a {:#010X}/{:#010X} b {:#010X}/{:#010X}",
                config.active,
                config.address_a_left,
                config.address_a_right,
                config.address_b_left,
                config.address_b_right,
            );
        }
        let length = (stride * buffer_height * bytes_per_pixel) as usize;
        let bytes = memory.peek(window_for(address), length);
        if bytes.len() < length {
            return None;
        }
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for row in 0..height {
            for column in 0..width {
                // a portrait framebuffer is turned back a quarter turn anticlockwise: the
                // screen's left column comes from the buffer's bottom row
                let (source_row, source_column) = if portrait {
                    (column, stride - 1 - row)
                } else {
                    (row, column)
                };
                let at = ((source_row * stride + source_column) * bytes_per_pixel) as usize;
                let pixel = format.decode(&bytes[at..at + bytes_per_pixel as usize]);
                rgba.extend_from_slice(&pixel);
            }
        }
        Some(Picture {
            width,
            height,
            address,
            rgba,
        })
    }

    /// what the two LCD controllers are set to scan out, as one line, so a run can say when the
    /// title swaps a buffer instead of only what the last frame looked like
    pub fn lcd_summary(&self) -> String {
        let describe = |config: &zakuro_gpu::FramebufferConfig| {
            format!(
                "active {} a {:#010X}/{:#010X} b {:#010X}/{:#010X} stride {}",
                config.active,
                config.address_a_left,
                config.address_a_right,
                config.address_b_left,
                config.address_b_right,
                config.stride,
            )
        };
        format!(
            "top [{}] bottom [{}]",
            describe(&self.core.framebuffers[0]),
            describe(&self.core.framebuffers[1]),
        )
    }

    /// the format the top screen scans out right now, for the report
    pub fn framebuffer_format(&self, screen: usize) -> ColorFormat {
        self.core
            .framebuffers
            .get(screen)
            .map(|config| config.color_format())
            .unwrap_or(ColorFormat::Rgba8)
    }

    /// both screens' current scan-out, the way GSP ImportDisplayCaptureInfo (0x0018)
    /// reports it: left address, right address, format and stride per screen, top first.
    /// The addresses stay guest virtual: that is what the guest handed SetBufferSwap and
    /// what its display transfer expects back.
    pub fn display_capture_info(&self) -> [u32; 8] {
        let describe = |config: &zakuro_gpu::FramebufferConfig| {
            [
                config.address_left(),
                config.address_right(),
                config.format,
                config.stride,
            ]
        };
        let top = describe(&self.core.framebuffers[0]);
        let bottom = describe(&self.core.framebuffers[1]);
        [
            top[0], top[1], top[2], top[3], bottom[0], bottom[1], bottom[2], bottom[3],
        ]
    }

    /// draw calls the command lists issued: a title that presents frames but issues none is
    /// still loading, not failing to draw
    pub fn draw_calls(&self) -> u64 {
        self.core.draw_calls
    }

    /// vertices the rasterizer actually shaded, the way `zakuro-gpu` counts them
    pub fn vertices_drawn(&self) -> u64 {
        self.core.vertices_drawn
    }
}

/// where the GPU's physical address actually lives in this memory: VRAM is one buffer with two
/// names, the physical base its registers carry and the window the title writes through
fn window_for(address: u32) -> u32 {
    if (crate::layout::VRAM_PADDR..crate::layout::VRAM_PADDR + crate::layout::VRAM_SIZE)
        .contains(&address)
    {
        address - crate::layout::VRAM_PADDR + crate::layout::VRAM_VADDR
    } else {
        address
    }
}

/// the way `zakuro-gpu` reaches guest memory. Every address a command carries is physical, so
/// the VRAM window goes through `window_for`; everything else — the heap the command lists and
/// framebuffers live in — is already where the host keeps it
struct Guest<'a> {
    memory: &'a mut Memory,
}

impl GpuMemory for Guest<'_> {
    /// every address a command list or register carries is physical, so it has to reach VRAM
    /// through the window the title writes it through — the same translation `read`/`write` apply
    fn translate(&self, address: u32) -> u32 {
        window_for(address)
    }

    fn read(&mut self, address: u32, out: &mut [u8]) {
        let window = window_for(address);
        // `MIRAI_GPU_READ_AT=<draw index>`: what the renderer fetches while one draw runs, so a
        // draw that paints nothing can be told from one that never sampled its texture
        if let Some(target) = gpu_read_target() {
            if DRAW_INDEX.load(std::sync::atomic::Ordering::Relaxed) == target {
                self.memory.read(0, window, out);
                let mut counts = std::collections::BTreeMap::<u32, (usize, u32)>::new();
                for pixel in out.chunks(3).take(64) {
                    let key = pixel
                        .iter()
                        .fold(0u32, |value, byte| (value << 8) | *byte as u32);
                    let entry = counts.entry(key).or_insert((0, 0));
                    entry.0 += 1;
                    entry.1 += 1;
                }
                let first: Vec<String> = counts
                    .keys()
                    .take(4)
                    .map(|key| format!("{key:06X}x{}", counts[key].0))
                    .collect();
                eprintln!(
                    "gpu read for draw #{target}: {address:#010X} -> {window:#010X} {} bytes, first colours [{}]",
                    out.len(),
                    first.join(" "),
                );
                return;
            }
        }
        // an address the GPU reaches that neither window covers: the heap lives above VRAM and
        // the gap between the two is where a title's own idea of VRAM would show up
        if std::env::var_os("MIRAI_VRAM").is_some()
            && (crate::layout::VRAM_PADDR + crate::layout::VRAM_SIZE..crate::layout::VRAM_VADDR)
                .contains(&address)
        {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 24 {
                let bytes = self.memory.peek(window, out.len());
                eprintln!(
                    "gpu read {address:#010X} ({window:#010X}) {}/{} bytes mapped",
                    bytes.iter().filter(|byte| **byte != 0).count(),
                    out.len(),
                );
            }
        }
        self.memory.read(0, window, out);
    }

    fn write(&mut self, address: u32, data: &[u8]) {
        self.memory.write(0, window_for(address), data);
    }
}
