//! The audio DSP's high level emulation: sample decoding, voice playback, mixing and output.
//!
//! The voice and mixer port is adapted from Zakuro's `dsp_voices` and `dsp_mixer`
//! (MIT, Copyright (c) 2026 fearkov). It talks to the host's guest memory through
//! [`DspMemoryExt`] instead of Zakuro's bus.

mod archive;
mod mixer;
mod output;
mod voices;
mod watch;

pub use archive::{Archive, Sound, WaveRef};
pub use mixer::{Layout as MixerLayout, Mixer};
pub use output::Output;
pub use voices::{current_region, Frame, Layout as VoicesLayout, Voices};
pub use watch::SoundWatch;

use crate::mem::Memory;
use std::io::{Seek, SeekFrom, Write};

/// The DSP's DRAM address in guest memory.
pub const DSP_RAM_VADDR: u32 = crate::layout::DSP_RAM_VADDR;
/// The rate the DSP's 160-sample frames run at: the CPU clock divided by 8192.
pub const SAMPLE_RATE: f64 = 268_111_856.0 / 8192.0;
/// Where the DSP sees its own RAM inside the shared memory region.
pub const DSP_DRAM_OFFSET: u32 = 0x40000;

/// Converts a DSP-local address to a guest address.
pub fn dsp_dram_to_arm(address: u32) -> u32 {
    DSP_RAM_VADDR + (address << 1) + DSP_DRAM_OFFSET
}

/// Zakuro-style word accessors over the host's guest memory.
pub trait DspMemoryExt {
    fn read8(&mut self, address: u32) -> u8;
    fn read16(&mut self, address: u32) -> u16;
    fn read32(&mut self, address: u32) -> u32;
    fn write8(&mut self, address: u32, value: u8);
    fn write16(&mut self, address: u32, value: u16);
    fn write32(&mut self, address: u32, value: u32);
    fn read_bytes(&mut self, address: u32, out: &mut [u8]);
    fn write_bytes(&mut self, address: u32, bytes: &[u8]);
    fn is_readable(&self, address: u32, length: u32) -> bool;
    fn is_writable(&self, address: u32, length: u32) -> bool;
}

impl DspMemoryExt for Memory {
    fn read8(&mut self, address: u32) -> u8 {
        self.read_u8(0, address)
    }

    fn read16(&mut self, address: u32) -> u16 {
        self.read_u16(0, address)
    }

    fn read32(&mut self, address: u32) -> u32 {
        self.read_u32(0, address)
    }

    fn write8(&mut self, address: u32, value: u8) {
        self.write_u8(0, address, value);
    }

    fn write16(&mut self, address: u32, value: u16) {
        self.write_u16(0, address, value);
    }

    fn write32(&mut self, address: u32, value: u32) {
        self.write_u32(0, address, value);
    }

    fn read_bytes(&mut self, address: u32, out: &mut [u8]) {
        self.read(0, address, out);
    }

    fn write_bytes(&mut self, address: u32, bytes: &[u8]) {
        self.write(0, address, bytes);
    }

    fn is_readable(&self, address: u32, length: u32) -> bool {
        pages(address, length).all(|page| self.region_at(page).is_some())
    }

    fn is_writable(&self, address: u32, length: u32) -> bool {
        pages(address, length)
            .all(|page| self.region_at(page).is_some_and(|region| region.writable))
    }
}

fn pages(address: u32, length: u32) -> impl Iterator<Item = u32> {
    let first = address >> 12;
    let last = address.wrapping_add(length.saturating_sub(1)) >> 12;
    (first..=last).map(|page| page << 12)
}

/// The three voices/mixer layouts, resolved once from the DSP's address table.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub voices: VoicesLayout,
    pub mixer: MixerLayout,
}

impl Layout {
    pub fn new() -> Layout {
        Layout {
            voices: VoicesLayout {
                configurations: dsp_dram_to_arm(0x9E92),
                statuses: dsp_dram_to_arm(0x8680),
                coefficients: dsp_dram_to_arm(0xA792),
                frame_counter: dsp_dram_to_arm(0xBFFF),
            },
            mixer: MixerLayout {
                configuration: dsp_dram_to_arm(0x9430),
                final_samples: dsp_dram_to_arm(0x8540),
                intermediate_samples: dsp_dram_to_arm(0x9492),
            },
        }
    }
}

/// One of the hardware's sixteen sound channels. The game's DSP renders it unless the host
/// has taken that channel over with its own decoder; then `player` holds the samples while
/// the title's own gain and pause flag still decide what is heard.
#[derive(Debug, Default)]
pub struct Channel {
    pub player: Option<crate::stream::Player>,
    pub gain: f32,
    pub ramp_to: f32,
    pub ramp_step: f32,
    pub paused: bool,
    /// A player installed, but the title's own voice has not begun consuming it yet.
    /// The host stays silent until the voice starts, so the music begins on the frame
    /// the game's audio begins instead of wherever the voice was assigned.
    pub preroll: bool,
}

/// Writes every mixed frame to a WAV file, so a recording of the host's playback can
/// be compared with the title's own voices (see `MIRAI_NO_CHANNEL_STREAMS`).
#[derive(Debug)]
struct WavDump {
    file: std::fs::File,
    samples: u32,
}

impl WavDump {
    /// Opens `MIRAI_WAV` when set and writes a placeholder RIFF header.
    fn from_env() -> Option<WavDump> {
        let path = std::env::var_os("MIRAI_WAV")?;
        let mut file = match std::fs::File::create(&path) {
            Ok(file) => file,
            Err(error) => {
                eprintln!("wav: {path:?}: {error}");
                return None;
            }
        };
        let rate = SAMPLE_RATE.round() as u32;
        let header = |data: u32| -> Vec<u8> {
            let riff = 36 + data;
            let mut bytes = Vec::with_capacity(44);
            bytes.extend_from_slice(b"RIFF");
            bytes.extend_from_slice(&riff.to_le_bytes());
            bytes.extend_from_slice(b"WAVEfmt ");
            bytes.extend_from_slice(&16u32.to_le_bytes());
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&2u16.to_le_bytes());
            bytes.extend_from_slice(&rate.to_le_bytes());
            bytes.extend_from_slice(&(rate * 4).to_le_bytes());
            bytes.extend_from_slice(&4u16.to_le_bytes());
            bytes.extend_from_slice(&16u16.to_le_bytes());
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&data.to_le_bytes());
            bytes
        };
        if let Err(error) = file.write_all(&header(0)) {
            eprintln!("wav: {error}");
            return None;
        }
        eprintln!("wav: recording to {path:?}");
        Some(WavDump { file, samples: 0 })
    }

    fn write(&mut self, frame: &Frame) {
        let mut bytes = Vec::with_capacity(frame.len() * 4);
        for sample in frame {
            bytes.extend_from_slice(&sample[0].to_le_bytes());
            bytes.extend_from_slice(&sample[1].to_le_bytes());
        }
        if let Err(error) = self.file.write_all(&bytes) {
            eprintln!("wav: {error}");
            return;
        }
        self.samples += frame.len() as u32;
    }

    fn finish(&mut self) {
        let data = self.samples * 4;
        let riff = 36 + data;
        if self.file.seek(SeekFrom::Start(4)).is_ok() {
            let _ = self.file.write_all(&riff.to_le_bytes());
        }
        if self.file.seek(SeekFrom::Start(40)).is_ok() {
            let _ = self.file.write_all(&data.to_le_bytes());
        }
        let _ = self.file.flush();
        eprintln!("wav: wrote {} samples", self.samples);
    }
}

/// One DSP engine, keeping the voices, the mixer and the output list.
#[derive(Debug)]
pub struct Audio {
    pub voices: Voices,
    pub mixer: Mixer,
    pub layout: Layout,
    output: Vec<[i16; 2]>,
    ticks: u64,
    /// Whether the DSP's own voices may be heard. The host decodes the title's sound
    /// files itself, so the emulated voices only advance the title's counters; keeping
    /// them out of the mix is the project's architecture, and `MIRAI_DSP_RENDER=1` brings
    /// them back as a reference while diagnosing.
    render_dsp: bool,
    /// `MIRAI_WAV`: every mixed frame goes to this file, for comparing recordings.
    wav: Option<WavDump>,
    /// The sixteen sound channels. Only a channel the host decodes carries a player.
    pub channels: [Channel; 16],
}

impl Default for Audio {
    fn default() -> Self {
        Audio {
            voices: Voices::default(),
            mixer: Mixer::default(),
            layout: Layout::new(),
            output: Vec::new(),
            ticks: 0,
            render_dsp: std::env::var_os("MIRAI_DSP_RENDER").is_some_and(|value| value == "1"),
            wav: WavDump::from_env(),
            channels: std::array::from_fn(|_| Channel {
                gain: 1.0,
                ..Channel::default()
            }),
        }
    }
}

impl Audio {
    /// Puts the host's own decoder on `channel`.
    pub fn set_stream(&mut self, channel: usize, player: crate::stream::Player) {
        let ch = &mut self.channels[channel];
        ch.player = Some(player);
        ch.gain = 1.0;
        ch.ramp_to = 1.0;
        ch.ramp_step = 0.0;
        ch.preroll = true;
        // The pause flag belongs to the stream the title paused, not to the channel for
        // ever: the title stops a sound by pausing it and releasing its voice, and the
        // next sound that takes the channel starts unpaused. Without this reset the room
        // BGM after a song comes up on a pause left behind by the song's last stream and
        // stays silent.
        ch.paused = false;
    }

    /// Advances a channel's gain by one video frame.
    pub fn advance_gain(&mut self, channel: usize) {
        let ch = &mut self.channels[channel];
        if ch.ramp_step == 0.0 {
            return;
        }
        ch.gain += ch.ramp_step;
        if (ch.ramp_to - ch.gain).abs() <= ch.ramp_step.abs() {
            ch.gain = ch.ramp_to;
            ch.ramp_step = 0.0;
        }
    }

    /// Produces one frame of stereo samples, exactly the host clock's audio frame.
    pub fn tick(&mut self, memory: &mut Memory) -> Frame {
        self.ticks += 1;
        let read = current_region(memory, self.layout.voices);
        if std::env::var_os("MIRAI_DSP_LOG").is_some() && self.ticks.is_multiple_of(600) {
            eprintln!(
                "dsp: tick {} region {read} counters {} / {}, {}",
                self.ticks,
                memory.read16(self.layout.voices.frame_counter),
                memory.read16(self.layout.voices.frame_counter + 0x2_0000),
                self.voices.summary(),
            );
        }
        let mixes = self.voices.tick(memory, self.layout.voices);
        let mut frame = self.mixer.tick(memory, self.layout.mixer, read, mixes);
        // The emulated voices keep the title's counters moving but are not heard: the
        // host's own decoders are the only sound source.
        if !self.render_dsp {
            frame.fill([0, 0]);
        }
        // MIRAI_DSP_RMS: what the title's own voices make, before the host adds anything.
        // A fade the title applies itself shows up as a sloping envelope here.
        if std::env::var_os("MIRAI_DSP_RMS").is_some() {
            let energy: f64 = frame
                .iter()
                .map(|s| (s[0] as f64) * (s[0] as f64))
                .sum::<f64>()
                / frame.len() as f64;
            eprintln!("dsp_rms: tick={} rms={:.1}", self.ticks, energy.sqrt());
        }
        // MIRAI_HOST_MUTE: keep every host decoder running but leave the host's own mix
        // out, so a recording carries only the title's DSP voices. A measurement switch.
        let host_mute = std::env::var_os("MIRAI_HOST_MUTE").is_some();
        let log_channel = std::env::var_os("MIRAI_CHANNEL_LOG").is_some();
        for (index, ch) in self.channels.iter_mut().enumerate() {
            if log_channel && self.ticks.is_multiple_of(20) {
                if let Some(player) = &ch.player {
                    eprintln!(
                        "channel: tick={} ch={index} pos={} len={} gain={} paused={} preroll={}",
                        self.ticks,
                        player.position(),
                        player.len(),
                        ch.gain,
                        ch.paused,
                        ch.preroll
                    );
                }
            }
            if ch.paused || ch.preroll {
                continue;
            }
            if let Some(player) = &mut ch.player {
                // Diagnostic mute still runs decoding, interpolation and playback-head advance so
                // the real load can be measured.
                player.mix_gain(&mut frame, if host_mute { 0.0 } else { ch.gain });
            }
        }
        if let Some(wav) = self.wav.as_mut() {
            wav.write(&frame);
        }
        frame
    }

    /// How many audio frames the mixer has produced; one frame is 160 samples.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// Pushes a frame into the output list the host's audio backend consumes.
    pub fn push(&mut self, frame: Frame) {
        self.output.extend_from_slice(&frame);
        // a host that has not started its output yet must not grow this forever
        const MAX_OUTPUT: usize = 32_768;
        if self.output.len() > MAX_OUTPUT {
            let excess = self.output.len() - MAX_OUTPUT;
            self.output.drain(..excess);
        }
    }

    pub fn drain(&mut self) -> Vec<[i16; 2]> {
        std::mem::take(&mut self.output)
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        if let Some(wav) = self.wav.as_mut() {
            wav.finish();
        }
    }
}
