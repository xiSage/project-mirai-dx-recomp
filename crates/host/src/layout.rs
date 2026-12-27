//! Where a 3DS process's memory lives, and how one title's image lands in it.
//!
//! The addresses are the console's own process layout (the same facts `zakuro-common`'s
//! `memory_map` carries); the host owns the buffers instead of a kernel. Only the ranges
//! the title needs are mapped: the image, the main thread's stack and TLS page, and the two
//! read-only pages the CRT reads before it does anything else. The heap and shared
//! memory are deliberately absent — `svcControlMemory` and the services own those.

use crate::mem::{Memory, PAGE_SIZE};

/// where the ExeFS `.code` image gets mapped
#[allow(dead_code)] // the mapping checks every segment sits above this; the address comes from the exheader
pub const PROCESS_IMAGE_VADDR: u32 = 0x0010_0000;
/// base of the region `svcControlMemory(HEAP)` carves out (unused for now)
#[allow(dead_code)] // handed to svcControlMemory
pub const HEAP_VADDR: u32 = 0x0800_0000;
/// shared memory blocks land here; the main thread's stack ends where it starts
pub const SHARED_MEMORY_VADDR: u32 = 0x1000_0000;
/// how much of that window is backed before anything maps a block into it. The title reaches
/// for the first pages on its own (the GPU thread keeps a pointer at +0x800), so a bare window
/// is enough until svcMapMemoryBlock decides the real extents
pub const SHARED_MEMORY_SIZE: u32 = 0x0010_0000;
/// read-only page the kernel fills with hardware/firmware info
pub const CONFIG_MEM_VADDR: u32 = 0x1FF8_0000;
/// the DSP's data memory as the process sees it (3dbrew's DSP RAM window). The DSP service's
/// ConvertProcessAddressFromDspDram lands here, and the audio driver writes its voice
/// structures straight into it: a window that is not backed turns every one of those stores
/// into a dropped write the driver cannot read back
pub const DSP_RAM_VADDR: u32 = 0x1FF0_0000;
/// the window runs up to the config page; the console's DSP memory is 512 KiB
pub const DSP_RAM_SIZE: u32 = CONFIG_MEM_VADDR - DSP_RAM_VADDR;
/// the console's VRAM as the process sees it (zakuro-common's `VRAM_VADDR`/`VRAM_SIZE`): the
/// GPU draws the framebuffers and uploads textures here, and a title that clears a screen with
/// MemoryFill or writes a texture itself goes through the same window
pub const VRAM_VADDR: u32 = 0x1F00_0000;
/// the same memory as the GPU's own registers see it: a colour buffer or a display transfer's
/// source is a physical address, and the pictures the title draws only reach the screen when
/// this window and `VRAM_VADDR` are one buffer
pub const VRAM_PADDR: u32 = 0x1800_0000;
/// six MiB, two banks of three
pub const VRAM_SIZE: u32 = 0x0060_0000;
/// read-only page the kernel keeps updating (time, battery, wifi)
pub const SHARED_PAGE_VADDR: u32 = 0x1FF8_1000;
/// per-thread local storage; thread N gets TLS_AREA_VADDR + N * TLS_ENTRY_SIZE
pub const TLS_AREA_VADDR: u32 = 0x1FF8_2000;
pub const TLS_ENTRY_SIZE: usize = 0x200;
pub const TLS_SLOTS: usize = 32;

fn pages(bytes: u32) -> u32 {
    bytes.div_ceil(PAGE_SIZE as u32)
}

/// One of the three code segments as it ends up in guest memory.
///
/// `name` and `mapped` are for reports and layout checks (which segment got how many pages);
/// the mapping output itself only uses `address` and `size`.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct Segment {
    pub name: &'static str,
    pub address: u32,
    /// guest range actually backed in the page tables (page-aligned)
    pub mapped: u32,
    /// bytes the segment's own contents take
    pub size: u32,
}

/// The pieces of the process image the host has to know by name.
#[derive(Debug, Clone)]
pub struct Image {
    pub title: String,
    pub text: Segment,
    pub rodata: Segment,
    pub data: Segment,
    pub bss_start: u32,
    pub bss_size: u32,
    pub entry: u32,
    pub stack_top: u32,
    pub stack_base: u32,
    pub tls: u32,
}

impl Image {
    pub fn describe(&self) -> String {
        format!(
            "title={} text={:#010X}+{:#X} rodata={:#010X}+{:#X} data={:#010X}+{:#X} bss={:#010X}+{:#X} entry={:#010X} stack={:#010X}..{:#010X} tls={:#010X}",
            self.title,
            self.text.address,
            self.text.size,
            self.rodata.address,
            self.rodata.size,
            self.data.address,
            self.data.size,
            self.bss_start,
            self.bss_size,
            self.entry,
            self.stack_base,
            self.stack_top,
            self.tls,
        )
    }
}

/// Lays `code` (the decompressed ExeFS `.code`: text, rodata, data back to back, each
/// page-aligned) into a fresh `Memory`, together with the stack, TLS and kernel pages.
///
/// The section offsets follow the exheader's page counts, which is how the console
/// lays them out — not the segments' byte sizes.
pub fn load(memory: &mut Memory, exheader: &ctr_rom::ExHeader, code: &[u8]) -> Image {
    let text_pages = exheader.text.num_pages;
    let rodata_pages = exheader.rodata.num_pages;
    let data_pages = exheader.data.num_pages;
    let text_at = 0usize;
    let rodata_at = (text_pages * PAGE_SIZE as u32) as usize;
    let data_at = ((text_pages + rodata_pages) * PAGE_SIZE as u32) as usize;

    let segment =
        |name: &'static str, info: &ctr_rom::CodeSetInfo, at: usize| -> (Segment, Vec<u8>) {
            let mapped = info.num_pages * PAGE_SIZE as u32;
            let mut bytes = vec![0u8; mapped as usize];
            // the image can be short of the last segment's page-aligned end; those bytes stay zero
            let end = (at + info.size as usize).min(code.len()).max(at);
            bytes[..end - at].copy_from_slice(&code[at..end]);
            (
                Segment {
                    name,
                    address: info.address,
                    mapped,
                    size: info.size,
                },
                bytes,
            )
        };

    let (text, text_bytes) = segment(".text", &exheader.text, text_at);
    let (rodata, rodata_bytes) = segment(".rodata", &exheader.rodata, rodata_at);
    let (data, data_bytes) = segment(".data", &exheader.data, data_at);

    // BSS starts where .data's real bytes end; the part inside .data's last pages is
    // already zero there, so only the overhang gets pages of its own.
    let bss_start = exheader.data.address + exheader.data.size;
    let bss_end = bss_start + exheader.bss_size;
    let bss_page_start = exheader.data.address + data_pages * PAGE_SIZE as u32;
    let bss_overhang = bss_end.saturating_sub(bss_page_start);
    let bss_pages = pages(bss_overhang);
    let bss_mapped_size = (bss_pages * PAGE_SIZE as u32) as usize;

    let stack_size =
        (exheader.stack_size.max(0x4000) + (PAGE_SIZE as u32 - 1)) & !(PAGE_SIZE as u32 - 1);
    let stack_top = SHARED_MEMORY_VADDR;
    let stack_base = stack_top - stack_size;
    let tls = TLS_AREA_VADDR;

    memory.map(".text", text.address, text_bytes, false);
    memory.map(".rodata", rodata.address, rodata_bytes, false);
    memory.map(".data", data.address, data_bytes, true);
    if bss_mapped_size > 0 {
        memory.map(".bss", bss_page_start, vec![0u8; bss_mapped_size], true);
    }
    memory.map(".stack", stack_base, vec![0u8; stack_size as usize], true);
    memory.map(
        ".tls",
        tls & !(PAGE_SIZE as u32 - 1),
        vec![0u8; TLS_SLOTS * TLS_ENTRY_SIZE],
        true,
    );
    memory.map(".config", CONFIG_MEM_VADDR, config_page(), false);
    memory.map(".shared", SHARED_PAGE_VADDR, shared_page(), false);
    memory.map(
        ".mappable",
        SHARED_MEMORY_VADDR,
        vec![0u8; SHARED_MEMORY_SIZE as usize],
        true,
    );
    memory.map(".vram", VRAM_VADDR, vec![0u8; VRAM_SIZE as usize], true);
    memory.map(
        ".dsp-ram",
        DSP_RAM_VADDR,
        vec![0u8; DSP_RAM_SIZE as usize],
        true,
    );

    Image {
        title: exheader.title.clone(),
        text,
        rodata,
        data,
        bss_start,
        bss_size: bss_page_start + bss_mapped_size as u32 - bss_start,
        entry: exheader.text.address,
        stack_top,
        stack_base,
        tls,
    }
}

/// bytes of FCRAM the application's heap may use; libctru reads this from the config page
/// while it works out where the heap goes
const APP_MEMORY_BYTES: u32 = 0x0800_0000;

/// The kernel's config page: firmware, environment and the memory sizes libctru reads
/// (offset 0x40, the application memory size, is the one the boot path depends on).
fn config_page() -> Vec<u8> {
    let mut page = vec![0u8; PAGE_SIZE];
    let word = |page: &mut [u8], at: usize, value: u32| {
        page[at..at + 4].copy_from_slice(&value.to_le_bytes())
    };
    page[0] = 0x00; // kernel revision
    page[1] = 0x34; // minor
    page[2] = 0x02; // major
    word(&mut page, 0x10, 0x0000_0002); // syscore version
    page[0x14] = 0x01; // production environment
    page[0x15] = 0x01; // retail unit
    word(&mut page, 0x18, 0x0000_F297); // CTR SDK version
    word(&mut page, 0x30, 0); // system mode: retail production
    word(&mut page, 0x40, APP_MEMORY_BYTES);
    word(&mut page, 0x44, 0x0200_0000); // system region
    word(&mut page, 0x48, 0x0800_0000); // base region
    page[0x60] = 0x00;
    page[0x61] = 0x34;
    page[0x62] = 0x02;
    word(&mut page, 0x64, 0x0000_0002);
    word(&mut page, 0x68, 0x0000_F297);
    page
}

/// Milliseconds between the clock's epoch (1 January 1900) and the Unix epoch.
const EPOCH_TO_1900_MS: u64 = 2_208_988_800_000;

/// The ARM11's tick rate, which is what the page's `tick_to_second_coefficient` means.
const TICKS_PER_SECOND: u64 = 268_111_856;

/// The kernel's shared page: the clock and hardware state titles read from it.
///
/// The clock is not cosmetic: titles that keep a schedule (a room the player's partner
/// lives in, a gift that arrives at a time of day) read it from here and fall back to the
/// epoch, 1 January 1900, when it is left at zero. The wall time goes in as milliseconds
/// since 1900, next to the tick it was taken at; a reader adds the ticks since then.
fn shared_page() -> Vec<u8> {
    let mut page = vec![0u8; PAGE_SIZE];
    page[0x00] = 0; // current time slot
    page[0x04] = 1; // retail hardware
    page[0x05] = 2; // New 3DS
    let since_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    let since_1900 = since_unix + EPOCH_TO_1900_MS;
    for base in [0x20usize, 0x40] {
        page[base..base + 8].copy_from_slice(&since_1900.to_le_bytes());
        page[base + 8..base + 16].copy_from_slice(&0u64.to_le_bytes()); // tick it was taken at
        page[base + 16..base + 24].copy_from_slice(&TICKS_PER_SECOND.to_le_bytes());
        page[base + 24..base + 32].copy_from_slice(&0u64.to_le_bytes()); // tick offset
    }
    page
}
