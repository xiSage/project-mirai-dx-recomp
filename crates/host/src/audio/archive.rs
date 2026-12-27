//! The title's sound archive: `/sound/miku3ds.bcsar`.
//!
//! Every sound the engine starts names a sound id. The archive's audio table maps that id
//! to either an external stream file (`.bcstm`, music and long voices) or an internal wave
//! sound (`CWSD`) whose item list points into the wave archives (`CWAR`), where the actual
//! `CWAV` samples live. The host decodes those samples itself, so the game's audio comes
//! from the files the game shipped with instead of from the DSP's emulation.
//!
//! The tables are all relative-offset chains, exactly as the format stores them:
//!
//! * header: offset to the string, info and file partitions (`0x18`, `0x24`, `0x30`);
//! * info: offset tables at `info+8+u32(info+off)`, entries `{u16 type, u16 pad, u32 off}`;
//! * audio entry: `u32 file id` and the sound sub-type at `+0x0C` (`0x2201` stream,
//!   `0x2202` wave sound);
//! * file entry: `0x220D` external (path string at `+0x0C`) or `0x220C` internal
//!   (`u32 offset` at `+0x10` relative to `file partition + 8`, `u32 size` at `+0x14`);
//! * wave archive entry: `u32 file id`; the file is a `CWAR` of `CWAV` subs;
//! * `CWAV` info block: encoding byte, sample rate, loop start/end at `+0x10`/`+0x14`,
//!   channel records at `+0x1C`, each holding a sample reference and a `0x0300` DSP-ADPCM
//!   reference with that channel's own predictor coefficients.
//!
//! Layout verified against `CitricComposer`'s `b_wavO` reader and the title's own file.

/// One playing wave: a wave archive index and a wave index inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WaveRef {
    pub archive: u32,
    pub index: u32,
}

/// What a sound id names.
#[derive(Debug, Clone)]
pub enum Sound {
    /// A stream file inside the RomFS, at the volume the title's own entry names.
    Stream { path: String, volume: f32 },
    /// A wave sound: the exact wave this sound id plays. Several ids share one WSD
    /// file and differ only in which of its waves the entry names.
    Waves { wave: WaveRef, volume: f32 },
}

/// A decoded wave: interleaved stereo frames at the game's own rate.
#[derive(Debug, Clone)]
pub struct Wave {
    /// Caches and concurrent plays share read-only samples, so repeated hits do not copy the
    /// whole sound effect.
    pub samples: std::sync::Arc<[[i16; 2]]>,
    pub sample_rate: u32,
    /// The title asks this wave to repeat: the player wraps back to `loop_start` at the
    /// end instead of stopping.
    pub loops: bool,
    /// Where a looped wave restarts.
    pub loop_start: u32,
}

/// The parsed archive. Holds the whole file, because every table and sample lives in it.
pub struct Archive {
    data: Vec<u8>,
    strings: usize,
    files: usize,
    wave_archives: usize,
    audio: usize,
    audio_count: u32,
    file_count: u32,
    wave_archive_count: u32,
    /// Decoded waves by reference: an effect replayed a dozen times decodes once.
    decoded: std::collections::HashMap<WaveRef, Wave>,
}

struct Cwav {
    encoding: u8,
    sample_rate: u32,
    loops: bool,
    loop_start: u32,
    sample_count: u32,
    channels: Vec<CwavChannel>,
}

struct CwavChannel {
    /// absolute offset of this channel's ADPCM bytes
    data: usize,
    length: usize,
    coefficients: [[i16; 2]; 8],
    history: [i16; 2],
}

impl Archive {
    /// Parses the archive's table structure. The sample data is not touched until a wave
    /// is decoded, so this is cheap.
    pub fn parse(data: Vec<u8>) -> Result<Archive, String> {
        if !data.starts_with(b"CSAR") {
            return Err("not a CSAR archive".to_string());
        }
        let word = |at: usize| -> Option<u32> {
            data.get(at..at + 4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        let strings = word(0x18).ok_or("no string table")? as usize;
        let info = word(0x24).ok_or("no info table")? as usize;
        // `table()`: the offset table lives just past the info block header.
        let table = |header: usize| -> Result<usize, String> {
            let offset = word(info + header).ok_or("table offset out of the archive")? as usize;
            Ok(info + 8 + offset)
        };
        let audio = table(0x0C)?;
        let wave_archives = table(0x24)?;
        let file_table = table(0x3C)?;
        let count =
            |at: usize| word(at).ok_or_else(|| format!("count at {at:#X} is out of the archive"));
        let audio_count = count(audio)?;
        let file_count = count(file_table)?;
        let wave_archive_count = count(wave_archives)?;
        Ok(Archive {
            data,
            strings,
            files: file_table,
            wave_archives,
            audio,
            audio_count,
            file_count,
            wave_archive_count,
            decoded: std::collections::HashMap::new(),
        })
    }

    fn u16(&self, at: usize) -> Option<u16> {
        self.data
            .get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&self, at: usize) -> Option<u32> {
        self.data
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn entry_at(&self, table: usize, index: u32, entry_size: usize) -> Option<usize> {
        let relative = self.u32(table + 4 + index as usize * entry_size + 4)?;
        Some(table + relative as usize)
    }

    /// The name the archive gives a sound id, for logging.
    pub fn name(&self, sound: u32) -> Option<String> {
        let entry = self.audio_entry(sound)?;
        let string = self.u32(entry + 0x18)? as usize;
        let count = self.u32(self.strings + 0x18)?;
        if string >= count as usize {
            return None;
        }
        let at = self.strings + 0x1C + string * 12;
        let offset = self.u32(at + 4)? as usize;
        let length = self.u32(at + 8)? as usize;
        let start = self.strings + 0x18 + offset;
        let bytes = self.data.get(start..start + length.saturating_sub(1))?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    fn audio_entry(&self, sound: u32) -> Option<usize> {
        let index = sound & 0xFFFF;
        if index >= self.audio_count {
            return None;
        }
        self.entry_at(self.audio, index, 8)
    }

    /// What a sound id names: a stream file, or the waves a wave sound can play.
    pub fn sound(&self, sound: u32) -> Option<Sound> {
        let entry = self.audio_entry(sound)?;
        let file = self.u32(entry)?;
        let subtype = self.u16(entry + 0x0C)?;
        // The entry's volume byte is the level the title gives this sound: the engine
        // scales it by 1/127 and writes the result into the voice. Verified against the
        // engine's own voice objects (TOUCH_01 136/127 = 1.0706).
        let volume = *self.data.get(entry + 8)? as f32 / 127.0;
        match subtype {
            0x2201 => match self.file(file) {
                Some(File::External(path)) => Some(Sound::Stream { path, volume }),
                _ => None,
            },
            0x2202 => {
                let Some(File::Internal { offset, size }) = self.file(file) else {
                    return None;
                };
                let waves = self.wave_sound_waves(offset, size)?;
                // The detailed info the entry references begins with the wave index this
                // id plays. Several sounds point at one WSD file, and only this index tells
                // the touch sound from the enter sound.
                let detail = entry + self.u32(entry + 0x10)? as usize;
                let variant = self.u32(detail)? as usize;
                let wave = *waves.get(variant)?;
                Some(Sound::Waves { wave, volume })
            }
            _ => None,
        }
    }

    fn file(&self, file: u32) -> Option<File> {
        if file >= self.file_count {
            return None;
        }
        let entry = self.entry_at(self.files, file, 8)?;
        match self.u16(entry)? {
            0x220D => {
                let at = entry + 0x0C;
                let tail = self.data.get(at..)?;
                let length = tail.iter().position(|&byte| byte == 0)?;
                Some(File::External(
                    String::from_utf8_lossy(&tail[..length]).into_owned(),
                ))
            }
            0x220C => {
                let partition = self.u32(0x30)? as usize;
                let offset = partition + 8 + self.u32(entry + 0x10)? as usize;
                let size = self.u32(entry + 0x14)? as usize;
                Some(File::Internal { offset, size })
            }
            _ => None,
        }
    }

    /// The wave list of an internal `CWSD`: the info block's first structure holds a
    /// reference to a wave table of `{u32 id, u32 wave index}` entries.
    fn wave_sound_waves(&self, offset: usize, size: usize) -> Option<Vec<WaveRef>> {
        let blob = self.data.get(offset..offset + size)?;
        let word = |at: usize| -> Option<u32> {
            blob.get(at..at + 4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        let header = word(0x18)? as usize;
        let structure = header + 8;
        let relative = word(structure + 4)? as i32;
        let table = structure.checked_add_signed(relative as isize)?;
        let count = word(table)?;
        let mut waves = Vec::with_capacity(count as usize);
        for index in 0..count as usize {
            let at = table + 4 + index * 8;
            let id = word(at)?;
            let wave = word(at + 4)?;
            waves.push(WaveRef {
                archive: id & 0x00FF_FFFF,
                index: wave,
            });
        }
        Some(waves)
    }

    /// Decodes one `CWAV` out of its wave archive into interleaved stereo frames.
    pub fn decode_wave(&mut self, wave: WaveRef) -> Result<Wave, String> {
        if let Some(decoded) = self.decoded.get(&wave) {
            return Ok(decoded.clone());
        }
        let decoded = self.decode_wave_uncached(wave)?;
        self.decoded.insert(wave, decoded.clone());
        Ok(decoded)
    }

    fn decode_wave_uncached(&self, wave: WaveRef) -> Result<Wave, String> {
        if wave.archive >= self.wave_archive_count {
            return Err(format!(
                "wave archive {} is out of the archive",
                wave.archive
            ));
        }
        let entry = self
            .entry_at(self.wave_archives, wave.archive, 8)
            .ok_or("wave archive entry is out of the archive")?;
        let file = self
            .u32(entry)
            .ok_or("wave archive entry is out of the archive")?;
        let Some(File::Internal { offset, size }) = self.file(file) else {
            return Err(format!(
                "wave archive {} is not an internal file",
                wave.archive
            ));
        };
        let archive = self
            .data
            .get(offset..offset + size)
            .ok_or("wave archive is out of the archive")?;
        let (subfiles, _) = cwar_files(archive)?;
        let (start, length) = *subfiles.get(wave.index as usize).ok_or_else(|| {
            format!(
                "wave {} is out of a {} wave archive",
                wave.index,
                subfiles.len()
            )
        })?;
        let cwav = parse_cwav(&archive[start..start + length])?;
        let decoded = cwav.decode(&archive[start..start + length])?;
        if std::env::var_os("MIRAI_SOUND_STATS").is_some() {
            eprintln!(
                "archive: warc {} wave {}: subfile {start}+{length}, {} channels, {} samples, decoded {} frames",
                wave.archive,
                wave.index,
                cwav.channels.len(),
                cwav.sample_count,
                decoded.samples.len()
            );
        }
        Ok(decoded)
    }
}

enum File {
    External(String),
    Internal { offset: usize, size: usize },
}

/// A wave archive subfile: its `(offset, length)` in the archive's file section.
type Subfile = (usize, usize);
/// A wave archive's subfiles, and the `(offset, size)` of the file section holding them.
type CwarFiles = (Vec<Subfile>, Subfile);

/// `CWAR`: a 0x40 byte header, then 12-byte section entries `{u32 type, u32 offset, u32 size}`.
/// The `0x6800` info section holds `{u16 0x1F00, u16 pad, u32 offset, u32 size}` records
/// whose offset is relative to the file section's data start (`file offset + 8`).
fn cwar_files(archive: &[u8]) -> Result<CwarFiles, String> {
    let word = |at: usize| -> Option<u32> {
        archive
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let words = |at: usize| -> Option<(usize, usize)> {
        Some((word(at)? as usize, word(at + 4)? as usize))
    };
    let sections = word(0x10).ok_or("wave archive header is truncated")?;
    let mut info = None;
    let mut file = None;
    for index in 0..sections as usize {
        let at = 0x14 + index * 12;
        let kind = word(at).ok_or("wave archive section table is truncated")?;
        let position = words(at + 4).ok_or("wave archive section table is truncated")?;
        match kind {
            0x6800 => info = Some(position),
            0x6801 => file = Some(position),
            _ => {}
        }
    }
    let (info, _) = info.ok_or("wave archive has no info section")?;
    let (file, file_size) = file.ok_or("wave archive has no file section")?;
    let count = word(info + 8).ok_or("wave archive info is truncated")?;
    let mut files = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        let at = info + 12 + index * 12;
        let position = word(at + 4).ok_or("wave archive info is truncated")? as usize;
        let length = word(at + 8).ok_or("wave archive info is truncated")? as usize;
        files.push((file + 8 + position, length));
    }
    Ok((files, (file, file_size)))
}

/// Reads the `CWAV` header and its channel records.
fn parse_cwav(blob: &[u8]) -> Result<Cwav, String> {
    let word = |at: usize| -> Option<u32> {
        blob.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let half = |at: usize| -> Option<u16> {
        blob.get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    if blob.get(..4) != Some(b"CWAV") {
        return Err("not a CWAV file".to_string());
    }
    let info = word(0x18).ok_or("CWAV header is truncated")? as usize;
    let data = word(0x24).ok_or("CWAV header is truncated")? as usize;
    let encoding = *blob.get(info + 8).ok_or("CWAV info is truncated")?;
    let loops = *blob.get(info + 9).ok_or("CWAV info is truncated")? != 0;
    let sample_rate = word(info + 0x0C).ok_or("CWAV info is truncated")?;
    let loop_start = word(info + 0x10).ok_or("CWAV info is truncated")?;
    let sample_count = word(info + 0x14).ok_or("CWAV info is truncated")?;
    let channel_count = word(info + 0x1C).ok_or("CWAV info is truncated")?;
    if channel_count == 0 || channel_count > 2 {
        return Err(format!("CWAV has {channel_count} channels"));
    }
    // Channel records are referenced relative to the position of the channel count.
    let records = info + 0x1C;
    let mut references = Vec::with_capacity(channel_count as usize);
    for index in 0..channel_count as usize {
        references.push(
            word(records + 4 + index * 8 + 4).ok_or("CWAV channel table is truncated")? as usize,
        );
    }
    // Each channel record names the offset of the channel's samples and the offset of its
    // ADPCM table, both relative to the position of the channel count.
    let mut channels = Vec::with_capacity(channel_count as usize);
    let mut samples_at = Vec::with_capacity(channel_count as usize);
    for reference in &references {
        let record = records + reference;
        let sample = word(record + 4).ok_or("CWAV channel record is truncated")? as usize;
        let adpcm = half(record + 8).ok_or("CWAV channel record is truncated")?;
        let adpcm_offset = word(record + 12).ok_or("CWAV channel record is truncated")? as usize;
        let mut coefficients = [[0i16; 2]; 8];
        let mut history = [0i16; 2];
        if adpcm == 0x0300 {
            for (predictor, coefficient) in coefficients.iter_mut().enumerate() {
                let at = record + adpcm_offset + predictor * 4;
                *coefficient = [
                    half(at).ok_or("CWAV coefficients are truncated")? as i16,
                    half(at + 2).ok_or("CWAV coefficients are truncated")? as i16,
                ];
            }
            let start = record + adpcm_offset + 0x22;
            history = [
                half(start).ok_or("CWAV history is truncated")? as i16,
                half(start + 2).ok_or("CWAV history is truncated")? as i16,
            ];
        }
        samples_at.push(sample);
        channels.push(CwavChannel {
            data: 0,
            length: 0,
            coefficients,
            history,
        });
    }
    // The sample offsets are relative to the first sample after the 8-byte data block
    // header. Each channel's samples run to the next channel's start; the last runs to
    // the end of the data block.
    let block_end = word(data + 4)
        .map(|size| data + size as usize)
        .ok_or("CWAV data block is truncated")?;
    for index in 0..channels.len() {
        let begin = data + 8 + samples_at[index];
        let end = samples_at
            .get(index + 1)
            .map(|next| data + 8 + next)
            .unwrap_or(block_end);
        channels[index].data = begin;
        channels[index].length = end.saturating_sub(begin);
    }
    Ok(Cwav {
        encoding,
        sample_rate,
        loops,
        loop_start,
        sample_count,
        channels,
    })
}

impl Cwav {
    fn decode(&self, blob: &[u8]) -> Result<Wave, String> {
        if self.encoding != 2 {
            return Err(format!("CWAV encoding {} is not DSP ADPCM", self.encoding));
        }
        let count = self.sample_count as usize;
        let mut decoded = Vec::with_capacity(self.channels.len());
        for channel in &self.channels {
            let end = channel.data + channel.length;
            let bytes = blob
                .get(channel.data..end)
                .ok_or("CWAV samples are out of the file")?;
            decoded.push(decode_adpcm(
                bytes,
                count,
                &channel.coefficients,
                channel.history,
            ));
        }
        let frames = decoded.iter().map(Vec::len).min().unwrap_or(0);
        let mut samples = Vec::with_capacity(frames);
        for frame in 0..frames {
            let left = decoded[0][frame];
            let right = if decoded.len() > 1 {
                decoded[1][frame]
            } else {
                left
            };
            samples.push([left, right]);
        }
        Ok(Wave {
            samples: samples.into(),
            sample_rate: self.sample_rate,
            loops: self.loops,
            loop_start: self.loop_start,
        })
    }
}

/// One channel of DSP ADPCM, the same predictor the format uses everywhere: an 8-byte frame
/// holds a header (scale and predictor) and fourteen signed nibbles, and the predictor
/// history carries across frames so the samples are continuous.
fn decode_adpcm(
    bytes: &[u8],
    count: usize,
    coefficients: &[[i16; 2]; 8],
    history: [i16; 2],
) -> Vec<i16> {
    let mut out = Vec::with_capacity(count);
    let [mut yn1, mut yn2] = history.map(i32::from);
    for frame in bytes.as_chunks::<8>().0 {
        if out.len() >= count {
            break;
        }
        let header = frame[0];
        let scale = 1i32 << (header & 0xF);
        let predictor = ((header >> 4) & 7) as usize;
        let [c1, c2] = coefficients[predictor].map(i32::from);
        for &byte in &frame[1..] {
            for nibble in [byte >> 4, byte & 0xF] {
                let xn = ((nibble as i32) << 28 >> 28) * scale;
                let value = ((xn << 11) + 0x400 + c1 * yn1 + c2 * yn2) >> 11;
                let value = value.clamp(-32768, 32767);
                yn2 = yn1;
                yn1 = value;
                out.push(value as i16);
                if out.len() >= count {
                    break;
                }
            }
            if out.len() >= count {
                break;
            }
        }
    }
    out
}
