//! y2r:u, the colour converter the video player drives.
//!
//! The service is a small state machine: the title says what the incoming picture looks
//! like and where its planes are, then asks for a conversion and waits on the event that
//! says the pixels landed. Nothing here touches the GPU; the output buffer is ordinary
//! memory the title uploads as a texture itself.
//!
//! The shape of a conversion follows the hardware, and is taken from Azahar's
//! `src/core/hw/y2r.cpp`: the picture goes through in strips of 8 rows, each plane is read in
//! *transfer units* of `transfer_unit` bytes with `gap` bytes skipped between them (which is
//! how the video decoder's planes get their 512-byte rows out of 400 bytes of picture), and
//! the strip is written out as 8 by 8 tiles, swizzled in Morton order when the title asks for
//! block alignment.

use crate::mem::Memory;

/// where a plane lives: (address, bytes the title says it has, bytes per transfer unit, bytes
/// skipped between units). The last two are what make the plane's stride, and a plane whose
/// rows are not `transfer_unit` bytes wide reads as noise without them.
pub type Plane = Option<(u32, u32, u32, u32)>;

/// the coefficients a standard names, in the hardware's fixed point: Y, R_V, G_V, G_U, B_U,
/// then the three offsets. Taken from Azahar's `standard_coefficients`.
const STANDARD_COEFFICIENTS: [[i16; 8]; 4] = [
    [0x100, 0x166, 0xB6, 0x58, 0x1C5, -0x166F, 0x10EE, -0x1C5B], // ITU_Rec601
    [0x100, 0x193, 0x77, 0x2F, 0x1DB, -0x1933, 0xA7C, -0x1D51],  // ITU_Rec709
    [0x12A, 0x198, 0xD0, 0x64, 0x204, -0x1BDE, 0x10F2, -0x229B], // ITU_Rec601_Scaling
    [0x12A, 0x1CA, 0x88, 0x36, 0x21C, -0x1F04, 0x99C, -0x2421],  // ITU_Rec709_Scaling
];

/// where a pixel lands inside its 8 by 8 tile when the title asks for block alignment: the
/// tiles are the PICA's own, which put a pixel's bits down column by column
const MORTON: [u8; 64] = [
    0, 1, 4, 5, 16, 17, 20, 21, 2, 3, 6, 7, 18, 19, 22, 23, 8, 9, 12, 13, 24, 25, 28, 29, 10, 11,
    14, 15, 26, 27, 30, 31, 32, 33, 36, 37, 48, 49, 52, 53, 34, 35, 38, 39, 50, 51, 54, 55, 40, 41,
    44, 45, 56, 57, 60, 61, 42, 43, 46, 47, 58, 59, 62, 63,
];

/// plain rows, for the titles that do not ask for block alignment
const LINEAR: [u8; 64] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49,
    50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63,
];

/// the service's whole state: the settings a package parameter would carry, the planes, and
/// the event a finished conversion signals
pub struct Y2r {
    /// INPUT_YUV422_INDIV_8 = 0, YUV420_INDIV_8 = 1, YUV422_INDIV_16 = 2, YUV420_INDIV_16 = 3,
    /// YUV422_BATCH = 4
    pub input_format: u8,
    /// OUTPUT_RGB_32 = 0, RGB_24 = 1, RGB_16_555 = 2, RGB_16_565 = 3
    pub output_format: u8,
    pub rotation: u8,
    /// BLOCK_LINE = 0, BLOCK_8_BY_8 = 1
    pub block_alignment: u8,
    pub input_line_width: u16,
    pub input_lines: u16,
    pub standard_coefficient: u8,
    pub alpha: u16,
    /// the table the title can give in place of a standard: Y_A, R_V, G_V, G_U, B_U, then
    /// the three offsets
    pub coefficients: [i16; 8],
    pub sending_y: Plane,
    pub sending_u: Plane,
    pub sending_v: Plane,
    pub sending_yuv: Plane,
    pub receiving: Plane,
    /// the luma plane the last conversion read, so the next one can look at it again
    late_plane: Option<(u32, usize)>,
    pub transfer_end_interrupt: bool,
    /// the event `GetTransferEndEvent` handed out, so a conversion can signal it
    pub event: Option<u32>,
    /// conversions asked for, for the run report
    pub conversions: u64,
    /// the last conversion's shape: width, height, receiving address, bytes written
    pub last: Option<(u32, u32, u32, u32)>,
}

impl Default for Y2r {
    fn default() -> Self {
        Y2r {
            input_format: 0,
            output_format: 0,
            rotation: 0,
            block_alignment: 0,
            input_line_width: 1024,
            input_lines: 1024,
            standard_coefficient: 0,
            alpha: 0,
            coefficients: [0; 8],
            sending_y: None,
            sending_u: None,
            sending_v: None,
            sending_yuv: None,
            late_plane: None,
            receiving: None,
            transfer_end_interrupt: false,
            event: None,
            conversions: 0,
            last: None,
        }
    }
}

/// the same plane, `offset` bytes further in, for the strip that starts that many lines down
fn at_line(plane: (u32, u32, u32, u32), offset: usize) -> (u32, u32, u32, u32) {
    (
        plane.0.wrapping_add(offset as u32),
        plane.1,
        plane.2,
        plane.3,
    )
}

/// one pixel of the output, in the shape the output format asks for
fn put_pixel(out: &mut [u8], format: u8, r: u8, g: u8, b: u8, alpha: u8) {
    // the hardware writes every format with red in the high byte of the word it builds, so a
    // 24 or 32 bit pixel lands in memory red last: these are Azahar's `EncodeRGB8` and friends
    match format {
        1 => out[..3].copy_from_slice(&[b, g, r]),
        // RGB5A1: five bits of colour either side of the green, alpha in the low bit
        2 => {
            let value = ((r as u16 >> 3) << 11)
                | ((g as u16 >> 3) << 6)
                | ((b as u16 >> 3) << 1)
                | (alpha as u16 >> 7);
            out[..2].copy_from_slice(&value.to_le_bytes());
        }
        3 => {
            let value = ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3);
            out[..2].copy_from_slice(&value.to_le_bytes());
        }
        _ => out[..4].copy_from_slice(&[alpha, b, g, r]),
    }
}

impl Y2r {
    /// the bytes one output pixel takes
    fn bytes_per_pixel(&self) -> usize {
        match self.output_format {
            1 => 3,
            2 | 3 => 2,
            _ => 4,
        }
    }

    /// the table the conversion runs with: the title's own if it gave one, else the standard it
    /// named
    pub fn coefficients(&self) -> [i16; 8] {
        if self.coefficients.iter().any(|&value| value != 0) {
            return self.coefficients;
        }
        let index = (self.standard_coefficient as usize).min(STANDARD_COEFFICIENTS.len() - 1);
        STANDARD_COEFFICIENTS[index]
    }

    /// takes on the table of the standard the title named, like `SetStandardCoefficient` does
    pub fn use_standard(&mut self, standard: u8) {
        self.standard_coefficient = standard;
        let index = (standard as usize).min(STANDARD_COEFFICIENTS.len() - 1);
        self.coefficients = STANDARD_COEFFICIENTS[index];
    }

    /// one plane, one strip: `transfer_unit` bytes of picture then `gap` bytes skipped, repeated
    /// until `bytes` of picture have been read. A 16 bit format takes every other byte of a unit.
    fn receive(
        &self,
        pc: u32,
        memory: &mut Memory,
        plane: (u32, u32, u32, u32),
        bytes: usize,
        wide: bool,
        out: &mut [u8],
    ) {
        let (mut address, _, unit, gap) = plane;
        let unit = if unit == 0 { bytes as u32 } else { unit } as usize;
        let step = unit * if wide { 2 } else { 1 } + gap as usize;
        let mut taken = 0;
        while taken < bytes {
            let amount = unit.min(bytes - taken);
            if wide {
                let mut raw = vec![0u8; amount * 2];
                memory.read(pc, address, &mut raw);
                for (slot, pair) in out[taken..taken + amount]
                    .iter_mut()
                    .zip(raw.as_chunks::<2>().0)
                {
                    *slot = pair[0];
                }
            } else {
                memory.read(pc, address, &mut out[taken..taken + amount]);
            }
            taken += amount;
            address = address.wrapping_add(step as u32);
        }
    }

    /// StartConversion: read the planes, write the picture into the receiving buffer
    pub fn convert(&mut self, pc: u32, memory: &mut Memory) -> usize {
        // MIRAI_Y2R_LATE: look at the plane the previous conversion read, now that the decoder has
        // had a frame's worth of time to write it. Whether it changed says whether the conversion
        // is running ahead of the decoder, which would leave us converting the placeholder.
        if std::env::var_os("MIRAI_Y2R_LATE").is_some() {
            if let Some((address, len)) = self.late_plane {
                let bytes = memory.peek(address, len);
                let mut distinct = [false; 256];
                let mut count = 0;
                let mut hash = 0xcbf2_9ce4_8422_2325u64;
                for &byte in &bytes {
                    if !distinct[byte as usize] {
                        distinct[byte as usize] = true;
                        count += 1;
                    }
                    hash = (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3);
                }
                eprintln!(
                    "y2r: late plane {address:#010X} bytes {} distinct {count} hash {hash:016X}",
                    bytes.len()
                );
            }
        }
        let width = self.input_line_width as usize;
        let height = self.input_lines as usize;
        let Some(receiving) = self.receiving else {
            return 0;
        };
        let Some(y_plane) = self.sending_y.or(self.sending_yuv) else {
            return 0;
        };
        if width == 0 || height == 0 || width > 1024 || height > 1024 {
            return 0;
        }
        let wide = self.input_format == 2 || self.input_format == 3;
        let batch = self.input_format == 4;
        // 420 halves the chroma's rows; 422/16 bit keep one row of chroma per row of luma
        let half_height = self.input_format == 1 || self.input_format == 3;
        let coefficients = self.coefficients();
        let alpha = (self.alpha & 0xFF) as u8;

        let bytes_per_pixel = self.bytes_per_pixel();
        let tiles_across = width.div_ceil(8);
        // the receiving buffer is CDMAed out in units of transfer_unit bytes with a gap after each:
        // a unit is one strip of eight rows, and the gap keeps the rows of the picture on the pitch
        // the texture that samples the buffer expects
        let gap = self.receiving.map_or(0, |buffer| buffer.3 as usize);
        let strip_bytes = tiles_across * 64 * bytes_per_pixel + gap;
        let mut out = vec![0u8; strip_bytes * height.div_ceil(8)];
        // the guest asks for Block8x8, and the draw that follows reads the buffer as a texture, so
        // which of the two layouts the picture needs is not a matter of taste
        let block = match std::env::var("MIRAI_Y2R_BLOCK") {
            Ok(text) => text.trim() == "1",
            Err(_) => self.block_alignment == 1,
        };
        let remap: &[u8; 64] = if block { &MORTON } else { &LINEAR };
        let per_row = std::env::var("MIRAI_Y2R_ROWGAP").is_ok_and(|text| text.trim() == "1");

        // the picture goes through in strips of 8 rows, each strip written as whole tiles
        let data_bytes = tiles_across * 64 * bytes_per_pixel;
        // where the next line of a plane starts: `transfer_unit` bytes of picture plus the `gap`
        // the title keeps as pitch. A strip starts where the last one left off, so the address
        // moves on by a line for every line the strips have taken, not just by the unit alone.
        let line_step = |plane: (u32, u32, u32, u32), unit_hint: usize| {
            let unit = if plane.2 == 0 {
                unit_hint as u32
            } else {
                plane.2
            } as usize;
            unit * if wide { 2 } else { 1 } + plane.3 as usize
        };
        let y_step = line_step(y_plane, width);
        let chroma_width = width.div_ceil(2);
        let u_step = self.sending_u.map(|plane| line_step(plane, chroma_width));
        let v_step = self.sending_v.map(|plane| line_step(plane, chroma_width));
        let mut strip = 0;
        let mut row = 0;
        while row < height {
            let rows = (height - row).min(8);
            let mut luma = vec![0u8; width * rows];
            self.receive(
                pc,
                memory,
                at_line(y_plane, row * y_step),
                luma.len(),
                wide,
                &mut luma,
            );
            // MIRAI_Y2R_DUMP=<dir> keeps one strip's planes and the picture made from them, which
            // is the only way to tell a bad input layout from a bad conversion
            let dump = match std::env::var("MIRAI_Y2R_DUMP") {
                Ok(dir) => {
                    static SEEN: std::sync::atomic::AtomicUsize =
                        std::sync::atomic::AtomicUsize::new(0);
                    let index = SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let strips = height.div_ceil(8);
                    let at = std::env::var("MIRAI_Y2R_DUMP_AT")
                        .map_or(10, |text| text.trim().parse().unwrap_or(10));
                    ((index / strips) == at).then_some(dir)
                }
                Err(_) => None,
            };

            let chroma_width = width.div_ceil(2);
            let chroma_rows = if half_height { rows.div_ceil(2) } else { rows };
            let mut u_plane_data = vec![128u8; chroma_width * chroma_rows];
            let mut v_plane_data = vec![128u8; chroma_width * chroma_rows];
            // 420 halves the chroma's rows, so a strip of eight luma rows takes four chroma ones
            let chroma_line = if half_height { row / 2 } else { row };
            if !batch {
                if let (Some(plane), Some(step)) = (self.sending_u, u_step) {
                    self.receive(
                        pc,
                        memory,
                        at_line(plane, chroma_line * step),
                        u_plane_data.len(),
                        wide,
                        &mut u_plane_data,
                    );
                }
                if let (Some(plane), Some(step)) = (self.sending_v, v_step) {
                    self.receive(
                        pc,
                        memory,
                        at_line(plane, chroma_line * step),
                        v_plane_data.len(),
                        wide,
                        &mut v_plane_data,
                    );
                }
            }

            if let Some(dir) = &dump {
                for (name, bytes) in [
                    (format!("luma-{row}.raw"), &luma),
                    (format!("u-{row}.raw"), &u_plane_data),
                    (format!("v-{row}.raw"), &v_plane_data),
                ] {
                    if let Err(error) = std::fs::write(format!("{dir}/{name}"), bytes) {
                        eprintln!("y2r: cannot write {name}: {error}");
                    }
                }
            }

            let mut picture = vec![0u8; width * rows * bytes_per_pixel];
            for line in 0..rows {
                let chroma_line = if half_height { line / 2 } else { line };
                for column in 0..width {
                    let y = luma[line * width + column] as i32;
                    // the fixed point offsets below carry the -128 bias themselves, so the chroma
                    // goes in, and comes out, as the bytes the file holds
                    let (u, v) = if batch {
                        // YUYV: four bytes per two pixels, the chroma shared by the pair
                        let pair = (line * width + column) / 2 * 4;
                        (
                            luma.get(pair + 1).copied().unwrap_or(128) as i32,
                            luma.get(pair + 3).copied().unwrap_or(128) as i32,
                        )
                    } else {
                        let at = chroma_line * chroma_width + column / 2;
                        (u_plane_data[at] as i32, v_plane_data[at] as i32)
                    };
                    // the hardware's own fixed point, bit for bit, from Azahar's ConvertYUVToRGB
                    let c = &coefficients;
                    let c_y = c[0] as i32 * y;
                    let r = c_y + c[1] as i32 * v;
                    let g = c_y - c[2] as i32 * v - c[3] as i32 * u;
                    let b = c_y + c[4] as i32 * u;
                    let round = 0x18;
                    let red = ((r >> 3) + c[5] as i32 + round).clamp(0, 0x1FFF) >> 5;
                    let green = ((g >> 3) + c[6] as i32 + round).clamp(0, 0x1FFF) >> 5;
                    let blue = ((b >> 3) + c[7] as i32 + round).clamp(0, 0x1FFF) >> 5;
                    let at = (line * width + column) * bytes_per_pixel;
                    put_pixel(
                        &mut picture[at..at + bytes_per_pixel],
                        self.output_format,
                        red as u8,
                        green as u8,
                        blue as u8,
                        alpha,
                    );
                }
            }

            if let Some(dir) = &dump {
                if let Err(error) = std::fs::write(format!("{dir}/picture-{row}.raw"), &picture) {
                    eprintln!("y2r: cannot write picture-{row}.raw: {error}");
                }
            }

            // each strip of eight rows goes down as whole tiles (Block8x8) or as plain rows
            // (Linear); either way the strip starts after the gap that follows the previous one
            for tile in 0..tiles_across {
                for (index, mapped) in remap.iter().enumerate() {
                    let line = index / 8;
                    let column = index % 8;
                    let from = (line * width + tile * 8 + column) * bytes_per_pixel;
                    let within = if block {
                        (tile * 64 + *mapped as usize) * bytes_per_pixel
                    } else if per_row {
                        // rows on the pitch the texture samples the buffer with (MIRAI_Y2R_ROWGAP)
                        line * (width * bytes_per_pixel + gap / 8)
                            + (tile * 8 + column) * bytes_per_pixel
                    } else {
                        (line * width + tile * 8 + column) * bytes_per_pixel
                    };
                    let to = strip * strip_bytes + within;
                    out[to..to + bytes_per_pixel]
                        .copy_from_slice(&picture[from..from + bytes_per_pixel]);
                }
            }

            if let Some(dir) = &dump {
                // the same strip after the tiling, so the write layout can be compared against
                // the picture it came from instead of both being judged from the screen
                let from = strip * strip_bytes;
                let to = from + data_bytes;
                if let Err(error) = std::fs::write(format!("{dir}/recv-{row}.raw"), &out[from..to])
                {
                    eprintln!("y2r: cannot write recv-{row}.raw: {error}");
                }
            }

            row += rows;
            strip += 1;
        }

        // the DMA leaves the gaps alone, so each strip is written on its own instead of the whole
        // buffer with holes in it (the buffer ends where the last strip's picture ends)
        for piece in 0..out.len() / strip_bytes {
            let from = piece * strip_bytes;
            let address = receiving.0 + from as u32;
            memory.write(pc, address, &out[from..from + data_bytes]);
        }
        self.late_plane = Some((y_plane.0, y_plane.1 as usize));
        self.conversions += 1;
        self.last = Some((width as u32, height as u32, receiving.0, out.len() as u32));
        if std::env::var_os("MIRAI_Y2R_STATS").is_some() {
            let mut seen = [false; 256];
            let mut low = 255u8;
            let mut high = 0u8;
            let mut distinct = 0;
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            for &byte in &out {
                hash = (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3);
                if !seen[byte as usize] {
                    seen[byte as usize] = true;
                    distinct += 1;
                }
                low = low.min(byte);
                high = high.max(byte);
            }
            eprintln!(
                "y2r: conversion {} plane {:#010X} y {:?} u {:?} bytes {} distinct {distinct} practice {low}..{high} hash {hash:016X}",
                self.conversions,
                receiving.0,
                self.sending_y,
                self.sending_u,
                out.len()
            );
        }
        width * height
    }
}
