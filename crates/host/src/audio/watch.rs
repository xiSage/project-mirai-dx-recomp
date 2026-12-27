//! A read-only window onto the title's sound manager.
//!
//! The engine keeps one static object in `.bss` at `0x00807968`; its address is the word
//! the literal pool at `0x00105BF0` holds, and ten functions across the title load it from
//! their own pools. Initialisation runs from the main loop (`f_00104D1C`:
//! `f_0010EFCC` → `f_0010EF74` → `f_00115428`), and the per-frame update is `f_0010F2C4`.
//!
//! Offsets used here come from that update and from the initialiser, not from a guess:
//!
//! - 15 channels, `i` in `0..15`
//! - `+0x0A68 + i`      state byte (non-zero means the channel is parked/paused)
//! - `+0x052C + 4i`     the channel's voice object
//! - `+0x06B4 + 4i`     a second object the update hands work to
//! - `+0x0588 + 0x14i`  a 20-byte control block: `[+0]`, `[+4]`, `[+8] = -1`, `[+0xC] = -1`,
//!   `[+0x10]`; the update keeps a countdown in `[+8]` and a sample count in `[+0x10]`
//! - `+0x0798 + 0x2Ci`  queue begin, `+0x07A0` queue end, `+0x07B8` queue count; the ring
//!   holds eight 20-byte records
//! - `+0x0A77 + i`      "this channel has a voice to stop" byte
//! - `+0x0A2C + 4i`     a per-channel countdown the update decrements
//!
//! `MIRAI_SOUND_WATCH=1` prints a line whenever any of that changes, a `push`/`pop` line
//! carrying the record itself, and a heartbeat every ten seconds naming the busy channels.
//! Nothing here writes: the probe only reads, so a run with it on behaves exactly like a run
//! without it.

use std::time::Instant;

use crate::audio::DspMemoryExt;
use crate::mem::Memory;

/// where the sound manager lives: the static object the literal at `0x00105BF0` points at
pub const MANAGER: u32 = 0x0080_7968;
/// the engine has fifteen channels
const CHANNELS: u32 = 15;
/// one queue record, and how many records a queue holds
const RECORD: u32 = 0x14;
const QUEUE_SLOTS: u32 = 8;
/// how often the heartbeat says which channels are busy
const HEARTBEAT: f64 = 10.0;
/// how many thread ticks to let pass between two looks at the manager; a millisecond of
/// console time is a quarter of a million ticks, which keeps the probe under a percent of
/// the frame while still seeing every command the engine feeds its queues (it drains them
/// once a console frame, sixteen milliseconds apart)
const SAMPLE_EVERY: u64 = 250_000;

/// what one channel looked like the last time the probe printed it
#[derive(Clone, PartialEq, Eq, Default)]
struct Channel {
    state: u8,
    voice: u32,
    object: u32,
    queue_count: u32,
    queue_begin: u32,
    queue_end: u32,
    control: [u32; 5],
    stop_pending: u8,
    countdown: u32,
    /// the five words of the record the queue will hand over next, when there is one
    head_record: [u32; 5],
}

fn record_at(memory: &mut Memory, address: u32) -> [u32; 5] {
    [0, 1, 2, 3, 4].map(|slot| memory.read32(address + slot * 4))
}

impl Channel {
    fn read(memory: &mut Memory, index: u32) -> Channel {
        let control_at = MANAGER + 0x0588 + index * 0x14;
        let queue_at = MANAGER + 0x0798 + index * 0x2C;
        let queue_begin = memory.read32(queue_at);
        let queue_count = memory.read32(queue_at + 0x20);
        let head_record = if queue_count != 0 && queue_begin != 0 {
            record_at(memory, queue_begin)
        } else {
            [0; 5]
        };
        Channel {
            state: memory.read8(MANAGER + 0x0A68 + index),
            voice: memory.read32(MANAGER + 0x052C + index * 4),
            object: memory.read32(MANAGER + 0x06B4 + index * 4),
            queue_count,
            queue_begin,
            queue_end: memory.read32(queue_at + 8),
            control: [0, 1, 2, 3, 4].map(|slot| memory.read32(control_at + slot * 4)),
            stop_pending: memory.read8(MANAGER + 0x0A77 + index),
            countdown: memory.read32(MANAGER + 0x0A2C + index * 4),
            head_record,
        }
    }

    /// The record the last push added: the ring advanced `end` by one record, so the new one
    /// sits just behind it. The window is `QUEUE_SLOTS` records long and wraps at its start.
    fn pushed_record(&self, memory: &mut Memory) -> Option<[u32; 5]> {
        if self.queue_begin == 0 {
            return None;
        }
        let window = RECORD * QUEUE_SLOTS;
        let raw = self
            .queue_end
            .wrapping_sub(RECORD)
            .wrapping_sub(self.queue_begin);
        Some(record_at(memory, self.queue_begin + raw % window))
    }
}

/// The probe's own state: the last snapshot, so a line only goes out on a change.
pub struct SoundWatch {
    channels: Vec<Channel>,
    globals: [u32; 4],
    started: Instant,
    heartbeat: Instant,
    /// the tick count at which the next look is due
    next_sample: u64,
}

impl SoundWatch {
    /// Makes a probe when `MIRAI_SOUND_WATCH` is set, reading the manager as it stands now as
    /// the baseline (initialisation runs before the first frame, so the baseline is silent).
    pub fn start(memory: &mut Memory) -> Option<SoundWatch> {
        std::env::var_os("MIRAI_SOUND_WATCH")?;
        let now = Instant::now();
        let watch = SoundWatch {
            channels: (0..CHANNELS)
                .map(|index| Channel::read(memory, index))
                .collect(),
            globals: read_globals(memory),
            started: now,
            heartbeat: now,
            next_sample: 0,
        };
        eprintln!(
            "sound-watch: manager={MANAGER:#010X} channels={CHANNELS} record={RECORD:#X} slots={QUEUE_SLOTS}"
        );
        Some(watch)
    }

    /// One frame's look at the manager. A channel whose snapshot changed gets one line; a
    /// queue push or pop gets one line carrying the record, so the words that go in and come
    /// out can be read without guessing which slot moved.
    pub fn observe(&mut self, memory: &mut Memory, frames: u64, ticks: u64) {
        if ticks < self.next_sample {
            return;
        }
        self.next_sample = ticks + SAMPLE_EVERY;
        let elapsed = self.started.elapsed().as_secs_f64();
        let globals = read_globals(memory);
        if globals != self.globals {
            eprintln!(
                "sound-watch +{elapsed:.2}s f={frames} t={ticks} globals mode={:#010X} a8c={:#010X} a90={:#010X} bp={:#010X}",
                globals[0], globals[1], globals[2], globals[3]
            );
            self.globals = globals;
        }
        for index in 0..CHANNELS {
            let now = Channel::read(memory, index);
            let before = &mut self.channels[index as usize];
            if now.queue_count > before.queue_count {
                match now.pushed_record(memory) {
                    Some(record) => eprintln!(
                        "sound-watch +{elapsed:.2}s f={frames} t={ticks} push ch={index:02} q={}+{} rec=[{:08X},{:08X},{:08X},{:08X},{:08X}] begin={:#010X} end={:#010X}",
                        before.queue_count,
                        now.queue_count - before.queue_count,
                        record[0],
                        record[1],
                        record[2],
                        record[3],
                        record[4],
                        now.queue_begin,
                        now.queue_end
                    ),
                    None => eprintln!(
                        "sound-watch +{elapsed:.2}s f={frames} t={ticks} push ch={index:02} q={}+{} (no ring yet)",
                        before.queue_count,
                        now.queue_count - before.queue_count
                    ),
                }
            } else if now.queue_count < before.queue_count {
                eprintln!(
                    "sound-watch +{elapsed:.2}s f={frames} t={ticks} pop  ch={index:02} q={}-{} rec=[{:08X},{:08X},{:08X},{:08X},{:08X}]",
                    before.queue_count,
                    before.queue_count - now.queue_count,
                    before.head_record[0],
                    before.head_record[1],
                    before.head_record[2],
                    before.head_record[3],
                    before.head_record[4]
                );
            }
            if *before == now {
                continue;
            }
            eprintln!(
                "sound-watch +{elapsed:.2}s f={frames} t={ticks} ch={index:02} state={} voice={:#010X} obj={:#010X} st={} cd={} ctrl=[{:08X},{:08X},{:08X},{:08X},{:08X}] q={} begin={:#010X} end={:#010X}",
                now.state,
                now.voice,
                now.object,
                now.stop_pending,
                now.countdown,
                now.control[0],
                now.control[1],
                now.control[2],
                now.control[3],
                now.control[4],
                now.queue_count,
                now.queue_begin,
                now.queue_end,
            );
            *before = now;
        }
        if self.heartbeat.elapsed().as_secs_f64() >= HEARTBEAT {
            self.heartbeat = Instant::now();
            let mut busy = Vec::new();
            for (index, channel) in self.channels.iter().enumerate() {
                if channel.state != 0
                    || channel.voice != 0
                    || channel.queue_count != 0
                    || channel.object != 0
                {
                    busy.push(format!(
                        "{index:02}:state={} voice={:#010X} obj={:#010X} q={}",
                        channel.state, channel.voice, channel.object, channel.queue_count
                    ));
                }
            }
            if busy.is_empty() {
                busy.push("none".to_owned());
            }
            eprintln!(
                "sound-watch +{elapsed:.2}s f={frames} t={ticks} beat {}",
                busy.join(" ")
            );
        }
    }
}

/// Manager-wide words the main loop pokes when it suspends or resumes the engine.
fn read_globals(memory: &mut Memory) -> [u32; 4] {
    [
        memory.read32(MANAGER + 0x0730),
        memory.read32(MANAGER + 0x0A8C),
        memory.read32(MANAGER + 0x0A90),
        memory.read32(MANAGER + 0x072C),
    ]
}
