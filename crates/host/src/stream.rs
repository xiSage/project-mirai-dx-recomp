//! BCSTM (CTR Stream) reading, so a stream can be played by the host instead of by the
//! title's own DSP code.
//!
//! The layout is the one [3dbrew](https://docs.mikage.app/BCSTM/) documents and
//! vgmstream's `bcstm.c` reads: a small header with a section table, an INFO block whose
//! stream info describes fixed-size interleaved blocks, and a DATA block holding those
//! blocks per channel. Only what a stream needs is parsed here: DSP ADPCM streams with one
//! or more channels. PCM and IMA are rejected rather than guessed at.

use std::path::Path;

/// One parsed BCSTM stream. Offsets are relative to the start of the file.
#[derive(Debug, Clone)]
pub struct Bcstm {
    pub channels: usize,
    pub sample_rate: u32,
    pub num_samples: usize,
    pub block_count: usize,
    pub block_size: usize,
    pub block_samples: usize,
    pub last_block_size: usize,
    pub last_block_samples: usize,
    /// The last block is padded to this size in the file; decoding has to read the
    /// padding too, or the tail loses the samples that live in it.
    pub last_block_padded: usize,
    pub data_offset: usize,
    /// 16 coefficients per channel, in the order the ADPCM frames index them.
    pub coefficients: Vec<[i16; 16]>,
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, String> {
    bytes
        .get(offset..offset + 2)
        .map(|slice| u16::from_le_bytes([slice[0], slice[1]]))
        .ok_or_else(|| format!("BCSTM: 2 bytes at {offset:#X} are past the end"))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, String> {
    bytes
        .get(offset..offset + 4)
        .map(|slice| u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
        .ok_or_else(|| format!("BCSTM: 4 bytes at {offset:#X} are past the end"))
}

fn u8_at(bytes: &[u8], offset: usize) -> Result<u8, String> {
    bytes
        .get(offset)
        .copied()
        .ok_or_else(|| format!("BCSTM: byte at {offset:#X} is past the end"))
}

impl Bcstm {
    pub fn parse(bytes: &[u8]) -> Result<Bcstm, String> {
        if bytes.get(0..4) != Some(b"CSTM") {
            return Err("BCSTM: not a CSTM file".into());
        }
        let section_count = u16_at(bytes, 0x10)? as usize;
        let mut info_offset = None;
        let mut data_offset = None;
        for index in 0..section_count {
            let entry = 0x14 + index * 0x0C;
            let kind = u16_at(bytes, entry)?;
            let offset = u32_at(bytes, entry + 0x04)? as usize;
            match kind {
                0x4000 => info_offset = Some(offset),
                0x4002 => data_offset = Some(offset),
                _ => {}
            }
        }
        let info = info_offset.ok_or("BCSTM: no INFO section")?;
        let data = data_offset.ok_or("BCSTM: no DATA section")?;
        if bytes.get(info..info + 4) != Some(b"INFO") {
            return Err(format!(
                "BCSTM: INFO section at {info:#X} has no INFO magic"
            ));
        }
        if bytes.get(data..data + 4) != Some(b"DATA") {
            return Err(format!(
                "BCSTM: DATA section at {data:#X} has no DATA magic"
            ));
        }

        // Stream info is the 56-byte structure at INFO+0x20. The two references above
        // it point at the track and channel reference tables; only the channel one is
        // needed here.
        let stream = info + 0x20;
        let codec = u8_at(bytes, stream)?;
        if codec != 2 {
            return Err(format!("BCSTM: codec {codec} is not DSP ADPCM"));
        }
        let channels = u8_at(bytes, stream + 0x02)? as usize;
        if channels == 0 {
            return Err("BCSTM: no channels".into());
        }
        let sample_rate = u32_at(bytes, stream + 0x04)?;
        let num_samples = u32_at(bytes, stream + 0x0C)? as usize;
        let block_count = u32_at(bytes, stream + 0x10)? as usize;
        let block_size = u32_at(bytes, stream + 0x14)? as usize;
        let block_samples = u32_at(bytes, stream + 0x18)? as usize;
        let last_block_size = u32_at(bytes, stream + 0x1C)? as usize;
        let last_block_samples = u32_at(bytes, stream + 0x20)? as usize;
        let last_block_padded = u32_at(bytes, stream + 0x24)? as usize;
        if block_count == 0 || block_size == 0 || block_samples == 0 {
            return Err("BCSTM: empty block table".into());
        }

        // INFO+0x1C is the offset of the channel reference table, relative to the
        // stream-info reference field at INFO+0x08.
        let channel_table = info + 0x08 + u32_at(bytes, info + 0x1C)? as usize;
        let channel_count = u32_at(bytes, channel_table)? as usize;
        if channel_count < channels {
            return Err(format!(
                "BCSTM: channel table has {channel_count} entries for {channels} channels"
            ));
        }
        let mut coefficients = Vec::with_capacity(channels);
        for channel in 0..channels {
            let reference = channel_table + 0x04 + channel * 0x08;
            let kind = u16_at(bytes, reference)?;
            let offset = u32_at(bytes, reference + 0x04)? as usize;
            if kind != 0x4102 {
                return Err(format!(
                    "BCSTM: channel {channel} reference type {kind:#06X} is not channel info"
                ));
            }
            let channel_info = channel_table + offset;
            let adpcm_kind = u16_at(bytes, channel_info)?;
            let adpcm_offset = u32_at(bytes, channel_info + 0x04)? as usize;
            if adpcm_kind != 0x0300 {
                return Err(format!(
                    "BCSTM: channel {channel} ADPCM reference type {adpcm_kind:#06X} is not DSP ADPCM"
                ));
            }
            // The ADPCM parameters begin at the referenced structure; the 16
            // coefficients are its first 32 bytes.
            let params = channel_info + adpcm_offset;
            let mut table = [0i16; 16];
            for (index, coefficient) in table.iter_mut().enumerate() {
                *coefficient = u16_at(bytes, params + index * 2)? as i16;
            }
            coefficients.push(table);
        }

        // DATA's block header is 8 bytes and the sample data is aligned to 0x20.
        let data_start = data + 0x20;
        // The last block is shorter than the rest, so the full-size product would run
        // past the file by exactly that difference; only the start has to be in range.
        if data_start >= bytes.len() {
            return Err("BCSTM: data starts past the end of the file".into());
        }

        Ok(Bcstm {
            channels,
            sample_rate,
            num_samples,
            block_count,
            block_size,
            block_samples,
            last_block_size,
            last_block_samples,
            last_block_padded,
            data_offset: data_start,
            coefficients,
        })
    }

    /// Decode the whole stream into interleaved stereo frames. Mono streams are copied
    /// to both sides. The stream's declared sample count decides the length, so the
    /// padding at the end of the last block is dropped.
    pub fn decode(&self, bytes: &[u8]) -> Vec<[i16; 2]> {
        let mut channels: Vec<Vec<i16>> = vec![Vec::with_capacity(self.num_samples); self.channels];
        let mut history = vec![[0i16; 2]; self.channels];
        for block in 0..self.block_count {
            let last = block + 1 == self.block_count;
            let size = if last {
                self.last_block_padded.max(self.last_block_size).max(1)
            } else {
                self.block_size
            };
            let samples = if last {
                self.last_block_samples.max(1)
            } else {
                self.block_samples
            };
            for channel in 0..self.channels {
                // Blocks are stored channel after channel. The final block is shorter
                // and each channel's copy follows the previous one at that length.
                let stride = if last { size } else { self.block_size };
                let offset =
                    self.data_offset + block * self.channels * self.block_size + channel * stride;
                let end = (offset + size).min(bytes.len());
                if offset >= end {
                    continue;
                }
                let decoded = decode_channel(
                    &bytes[offset..end],
                    samples,
                    &self.coefficients[channel],
                    &mut history[channel],
                );
                channels[channel].extend(decoded);
            }
        }
        let frames = self
            .num_samples
            .min(channels.iter().map(Vec::len).min().unwrap_or(0));
        let mut out = Vec::with_capacity(frames);
        for frame in 0..frames {
            let left = channels[0][frame];
            let right = if self.channels > 1 {
                channels[1][frame]
            } else {
                left
            };
            out.push([left, right]);
        }
        out
    }

    pub fn duration_seconds(&self) -> f64 {
        self.num_samples as f64 / self.sample_rate.max(1) as f64
    }
}

/// Decode one channel block. DSP ADPCM frames are a header byte followed by seven bytes
/// holding fourteen signed 4-bit nibbles. The prediction keeps the last two samples, and
/// the history deliberately carries across block boundaries.
fn decode_channel(
    data: &[u8],
    count: usize,
    coefficients: &[i16; 16],
    history: &mut [i16; 2],
) -> Vec<i16> {
    let mut out = Vec::with_capacity(count);
    let [mut yn1, mut yn2] = history.map(|sample| sample as i32);
    for frame in data.as_chunks::<8>().0 {
        let header = frame[0];
        let scale = 1i32 << (header & 0xF);
        let predictor = ((header >> 4) & 7) as usize;
        let (c1, c2) = (
            coefficients[predictor * 2] as i32,
            coefficients[predictor * 2 + 1] as i32,
        );
        let mut decode = |nibble: u8| {
            let xn = (((nibble as i32) << 28) >> 28) * scale;
            let value = (((xn << 11) + 0x400 + c1 * yn1 + c2 * yn2) >> 11).clamp(-32768, 32767);
            yn2 = yn1;
            yn1 = value;
            value as i16
        };
        for &byte in &frame[1..] {
            if out.len() == count {
                *history = [yn1 as i16, yn2 as i16];
                return out;
            }
            out.push(decode(byte >> 4));
            if out.len() == count {
                *history = [yn1 as i16, yn2 as i16];
                return out;
            }
            out.push(decode(byte & 0xF));
        }
    }
    *history = [yn1 as i16, yn2 as i16];
    out
}

/// Keep the compressed data and decode it block by block as playback advances. A ready file
/// does not mean playback started; the driver's enable decides that.
#[derive(Debug)]
struct StreamSource {
    stream: Bcstm,
    bytes: Vec<u8>,
    /// Absolute sample position. Interpolation across blocks keeps the tail of the previous block.
    base: usize,
    /// the next block to decode
    next_block: usize,
    history: [[i16; 2]; 2],
    decoded: Vec<[i16; 2]>,
}

#[derive(Debug)]
pub struct Player {
    frames: std::sync::Arc<[[i16; 2]]>,
    /// set for a stream file: decoded blocks are appended here as playback advances
    source: Option<StreamSource>,
    /// Source sample position, kept fractional for interpolation while mixing.
    position: f64,
    step: f64,
    /// A wave the title asks to repeat wraps back here instead of stopping. Streams keep
    /// the title's own loop handling, so this stays empty for them.
    loop_start: Option<f64>,
}

impl Player {
    pub fn new(bytes: &[u8]) -> Result<Player, String> {
        Player::new_at(bytes, 0)
    }

    /// A player over a stream file that decodes blocks as it plays, starting `skip` source
    /// frames in. Parsing and the first block take well under a millisecond, so the caller
    /// can install it on the very frame the engine starts its voice.
    pub fn stream(stream: Bcstm, bytes: Vec<u8>, skip: usize) -> Result<Player, String> {
        if stream.channels > 2 {
            return Err("BCSTM: expected a mono or stereo stream".into());
        }
        let step = stream.sample_rate as f64 / crate::audio::SAMPLE_RATE;
        let block_samples = stream.block_samples.max(1);
        let position = skip.min(stream.num_samples);
        let base = position / block_samples * block_samples;
        let mut player = Player {
            frames: Default::default(),
            source: Some(StreamSource {
                next_block: base / block_samples,
                base,
                history: [[0i16; 2]; 2],
                decoded: Vec::new(),
                stream,
                bytes,
            }),
            position: position as f64,
            step,
            loop_start: None,
        };
        player.ensure(position + 2);
        Ok(player)
    }

    /// A player that begins `skip` source frames in. The title seeks its stream when a
    /// song starts at a chart offset or a menu previews the middle of a track, and the
    /// host has to start at the same place or the music runs ahead of the game.
    pub fn new_at(bytes: &[u8], skip: usize) -> Result<Player, String> {
        let stream = Bcstm::parse(bytes)?;
        let frames = stream.decode(bytes);
        let step = stream.sample_rate as f64 / crate::audio::SAMPLE_RATE;
        let position = (skip as f64).min(frames.len() as f64);
        Ok(Player {
            frames: frames.into(),
            source: None,
            position,
            step,
            loop_start: None,
        })
    }

    /// A player over samples the host decoded itself (a `CWAV` wave sound), resampled to
    /// the audio clock the same way a stream is: `sample_rate` from `rate`, linear
    /// interpolation, and no block boundaries to worry about.
    pub fn from_frames(frames: std::sync::Arc<[[i16; 2]]>, sample_rate: u32) -> Player {
        Player {
            frames,
            source: None,
            position: 0.0,
            step: sample_rate as f64 / crate::audio::SAMPLE_RATE,
            loop_start: None,
        }
    }

    /// Wraps playback back to `loop_start` instead of stopping at the end, for a wave the
    /// title's own file marks as looped.
    pub fn with_loop(mut self, loop_start: Option<usize>) -> Player {
        self.set_loop(loop_start);
        self
    }

    /// Changes whether the player repeats, for a sound whose engine voice begins or
    /// stops repeating after it started. `None` stops at the end again.
    pub fn set_loop(&mut self, loop_start: Option<usize>) {
        self.loop_start = loop_start
            .filter(|start| *start < self.frames.len())
            .map(|start| start as f64);
    }

    /// Decodes blocks until the window reaches `end` (an absolute sample index).
    fn ensure(&mut self, end: usize) {
        let Some(source) = self.source.as_mut() else {
            return;
        };
        let block_samples = source.stream.block_samples.max(1);
        while source.base + source.decoded.len() < end
            && source.next_block < source.stream.block_count
        {
            // Reclaim played samples only when moving to a new block, so a long track does not
            // repeatedly grow and copy the whole PCM buffer.
            let consumed = (self.position as usize)
                .saturating_sub(source.base)
                .min(source.decoded.len());
            source.decoded.drain(..consumed);
            source.base += consumed;
            let block = source.next_block;
            let last = block + 1 == source.stream.block_count;
            let count = if last {
                source.stream.last_block_samples.max(1)
            } else {
                block_samples
            };
            let mut channels: Vec<Vec<i16>> = Vec::with_capacity(source.stream.channels);
            for channel in 0..source.stream.channels {
                let stride = if last {
                    source
                        .stream
                        .last_block_padded
                        .max(source.stream.last_block_size)
                        .max(1)
                } else {
                    source.stream.block_size
                };
                let offset = source.stream.data_offset
                    + block * source.stream.channels * source.stream.block_size
                    + channel * stride;
                if offset >= source.bytes.len() {
                    channels.push(Vec::new());
                    continue;
                }
                let end = (offset + stride).min(source.bytes.len());
                let decoded = decode_channel(
                    &source.bytes[offset..end],
                    count,
                    &source.stream.coefficients[channel],
                    &mut source.history[channel],
                );
                channels.push(decoded);
            }
            let present = channels.iter().map(Vec::len).min().unwrap_or(0);
            for frame in 0..present {
                let left = channels[0][frame];
                let right = if source.stream.channels > 1 {
                    channels[1][frame]
                } else {
                    left
                };
                source.decoded.push([left, right]);
            }
            source.next_block += 1;
            if present == 0 {
                break;
            }
        }
    }

    /// The source frame the player is at, for comparing against the title's own play head.
    pub fn position(&self) -> usize {
        self.position as usize
    }

    pub fn len(&self) -> usize {
        match self.source.as_ref() {
            Some(source) => source.stream.num_samples,
            None => self.frames.len(),
        }
    }

    /// Mixes at `gain`, which is what the title's own volume follower does to this stream:
    /// it ramps the channel from 0 to full over the first second and back down at the end.
    pub fn mix_gain(&mut self, out: &mut [[i16; 2]; 160], gain: f32) {
        let gain = gain as f64;
        for frame in out.iter_mut() {
            self.ensure(self.position as usize + 2);
            let (a, b, fraction) = if self.source.is_some() {
                let source = match self.source.as_ref() {
                    Some(source) => source,
                    None => return,
                };
                let absolute = self.position as usize;
                if absolute < source.base || absolute - source.base + 1 >= source.decoded.len() {
                    return;
                }
                let index = absolute - source.base;
                (
                    source.decoded[index],
                    source.decoded[index + 1],
                    self.position - absolute as f64,
                )
            } else {
                if let Some(start) = self.loop_start {
                    // Wrap before the last sample is behind us: a 44100 Hz wave advances
                    // 1.347 output samples per mixed sample, so a pass can land inside the
                    // final sample. Testing only `position >= end` there leaves the player
                    // stuck in silence for good, which sounds like a one shot cut off
                    // instead of a loop.
                    let end = self.frames.len() as f64;
                    if self.position >= end - 1.0 {
                        let span = (end - start).max(1.0);
                        let overflow = (self.position - (end - 1.0)).max(0.0);
                        self.position = start + overflow % span;
                    }
                }
                let index = self.position as usize;
                if index + 1 >= self.frames.len() {
                    self.position = self.frames.len() as f64;
                    return;
                }
                (
                    self.frames[index],
                    self.frames[index + 1],
                    self.position - index as f64,
                )
            };
            let left = a[0] as f64 + (b[0] as f64 - a[0] as f64) * fraction;
            let right = a[1] as f64 + (b[1] as f64 - a[1] as f64) * fraction;
            frame[0] = (frame[0] as i32 + (left * gain).round() as i32).clamp(-32768, 32767) as i16;
            frame[1] =
                (frame[1] as i32 + (right * gain).round() as i32).clamp(-32768, 32767) as i16;
            self.position += self.step;
        }
    }
}

/// Write interleaved frames as a 16-bit PCM WAV. Used by `--dump-stream`, not by the game path.
#[allow(dead_code)] // kept for dumping a stream while diagnosing a file
pub fn write_wav(path: &Path, sample_rate: u32, frames: &[[i16; 2]]) -> Result<(), String> {
    use std::io::Write;
    let channels = 2u16;
    let bits = 16u16;
    let data_len = (frames.len() * 4) as u32;
    let mut file =
        std::fs::File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&(36 + data_len).to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&channels.to_le_bytes());
    header.extend_from_slice(&sample_rate.to_le_bytes());
    header.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    header.extend_from_slice(&4u16.to_le_bytes());
    header.extend_from_slice(&bits.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_len.to_le_bytes());
    file.write_all(&header)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    for frame in frames {
        file.write_all(&frame[0].to_le_bytes())
            .and_then(|_| file.write_all(&frame[1].to_le_bytes()))
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An optional local BCSTM named by `MIRAI_TEST_BCSTM`, for the decode and mixing tests
    /// that need a real file.
    fn optional_bcstm() -> Option<Vec<u8>> {
        let path = std::env::var_os("MIRAI_TEST_BCSTM")?;
        let path = std::path::PathBuf::from(path);
        match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                eprintln!("{}: {error}; skipping", path.display());
                None
            }
        }
    }

    #[test]
    fn streaming_matches_full_decode_across_blocks_and_seeks() {
        let stream = Bcstm {
            channels: 2,
            sample_rate: 44100,
            num_samples: 14 * 50,
            block_count: 50,
            block_size: 8,
            block_samples: 14,
            last_block_size: 8,
            last_block_samples: 14,
            last_block_padded: 8,
            data_offset: 0,
            coefficients: vec![[0; 16]; 2],
        };
        let bytes: Vec<u8> = (0..800).map(|n| (n % 127) as u8).collect();
        let all = stream.decode(&bytes);
        for skip in [0, 14, 41] {
            let mut full = Player::from_frames(all.clone().into(), stream.sample_rate);
            full.position = skip as f64;
            let mut live = Player::stream(stream.clone(), bytes.clone(), skip).unwrap();
            for _ in 0..4 {
                let mut expected = [[0, 0]; 160];
                let mut actual = [[0, 0]; 160];
                full.mix_gain(&mut expected, 1.0);
                live.mix_gain(&mut actual, 1.0);
                assert_eq!(actual, expected);
                assert!(live.source.as_ref().unwrap().decoded.len() <= stream.block_samples + 1);
            }
        }
    }

    #[test]
    fn decodes_a_local_bcstm() {
        let Some(bytes) = optional_bcstm() else {
            eprintln!("MIRAI_TEST_BCSTM is not set; skipping");
            return;
        };
        let stream = Bcstm::parse(&bytes).expect("the file parses");
        assert!(matches!(stream.channels, 1 | 2));
        assert!(stream.sample_rate > 0);
        let frames = stream.decode(&bytes);
        assert_eq!(frames.len(), stream.num_samples);
        assert!(
            frames.iter().any(|frame| frame[0] != 0 || frame[1] != 0),
            "decoded silence"
        );
        let peak = frames
            .iter()
            .map(|frame| frame[0].unsigned_abs())
            .max()
            .unwrap_or(0);
        assert!(peak > 0, "the whole track peaks at {peak}");
        eprintln!(
            "bcstm: {} frames, {:.2}s, peak {peak}",
            frames.len(),
            stream.duration_seconds()
        );
    }

    #[test]
    fn player_mixes_into_the_audio_frame() {
        let Some(bytes) = optional_bcstm() else {
            eprintln!("MIRAI_TEST_BCSTM is not set; skipping");
            return;
        };
        let stream = Bcstm::parse(&bytes).expect("the file parses");
        let mut player = Player::new(&bytes).expect("player");
        let mut mixed = false;
        // One second of 160-sample frames reaches past the fade-in.
        for _ in 0..(stream.sample_rate / 160 + 2) {
            let mut frame = [[0i16; 2]; 160];
            player.mix_gain(&mut frame, 1.0);
            mixed |= frame.iter().any(|sample| sample[0] != 0 || sample[1] != 0);
        }
        assert!(mixed, "the player produced only silence");
    }

    #[test]
    fn looped_wave_wraps_instead_of_stopping_in_the_last_sample() {
        // A 44100 Hz wave advances 1.347 output samples per mixed sample, so one pass can
        // land inside the final sample. The player must wrap there; testing only
        // `position >= end` leaves it stuck in silence for good, which sounds like a one
        // shot cut off instead of a loop.
        let frames: Vec<[i16; 2]> = vec![[1, 1]; 4096];
        let mut player = Player::from_frames(frames.into(), 44100).with_loop(Some(100));
        let mut silent_runs = 0;
        let mut loud = 0;
        for _ in 0..200 {
            let mut frame = [[0i16; 2]; 160];
            player.mix_gain(&mut frame, 1.0);
            let heard = frame.iter().filter(|sample| sample[0] != 0).count();
            if heard == 0 {
                silent_runs += 1;
            }
            loud += heard;
        }
        assert!(
            loud > 30_000,
            "the loop produced mostly silence ({loud} loud samples)"
        );
        assert!(
            silent_runs == 0,
            "{silent_runs} silent frames: the player stalled"
        );
        let position = player.position();
        assert!(
            (100..4096).contains(&position),
            "the wrapped player sits at {position}, outside its loop"
        );
    }
}
