//! The Japanese version's rhythm-game scene has its own song clock, advancing the chart by
//! elapsed microseconds. Keep that clock, shorten the frame interval, and scale the per-frame
//! animation and menu operations accordingly.

use super::{Engine, Memory};
use crate::kernel::FRAME_TICKS;

const SONG_DELTA: u32 = 0x004D_CC24;
const INPUT_REVISE: u32 = 0x004D_C810;
const TRACK_SAMPLE_PC: u32 = 0x0024_83F8;
const LAYOUT_RATE: u32 = 0x002E_CE5C;
const MIN_STEP: u32 = 0x003A_5C3C;
const ROOM_TURN: u32 = 0x001C_E6CC;
const ROOM_FOLLOW: u32 = 0x001C_E6C0;
const ROOM_RESET: u32 = 0x001C_E6C4;
const REPEAT_DELAY: u32 = 0x0082_F1F4;
const REPEAT_INTERVAL: u32 = 0x0082_F1F8;

// AET widget records in the Japanese version: the first word is the live instance pointer and
// +0x10 is the name. On leaving a screen the name may remain while the instance is cleared. The
// mode number alone is not enough: entering a song keeps the selected song number.
// The room's two pages share a background instance, while button names switch between SEL and
// NML with focus.
const ROOM_BG: u32 = 0x0054_D534;
const MENU_WIDGETS: [(u32, &[u8]); 4] = [
    (0x0054_A7E4, b"TITLE\0"),
    (ROOM_BG, b"BG_HOME_L\0"),
    (ROOM_BG, b"BG_HOME_R\0"),
    (0x0063_F570, b"SEL_LIST_CURSOR\0"),
];

fn active_widget(memory: &Memory) -> Option<u32> {
    MENU_WIDGETS.iter().find_map(|&(address, name)| {
        let region = memory.region_at(address)?;
        let record = &region.bytes[(address - region.base) as usize..];
        let ptr = u32::from_le_bytes(*record.first_chunk::<4>()?);
        (ptr != 0
            && memory.region_at(ptr).is_some()
            && record.get(16..16 + name.len()) == Some(name))
        .then_some(address)
    })
}

// One round of the original logic splits into 12 parts; at 60/90/120 each refresh runs 6/4/3
// parts respectively. Keep the remainder across rate changes. All character and eye updates
// share the round's decision, so timing must not count calls.
#[derive(Default)]
struct RoomClock {
    remaining: u32,
    active: bool,
    extra: bool,
    actor: Option<u32>,
}

impl RoomClock {
    fn advance(&mut self, fps: Option<u32>) {
        let Some(fps) = fps else {
            *self = Self::default();
            return;
        };
        self.active = true;
        let step = 12 / (fps / 30);
        self.extra = self.remaining >= step;
        if !self.extra {
            self.remaining += 12;
        }
        self.remaining -= step;
        self.actor = None;
    }
}

#[derive(Default)]
pub(super) struct FrameRate {
    song_updated: bool,
    menu: bool,
    target: Option<u32>,
    literals_routed: bool,
    room: RoomClock,
}

impl FrameRate {
    // Confirm on every main-loop pass that the song task is still running; a stale non-zero
    // value in memory is not enough.
    fn begin(&mut self, requested: Option<u32>, delta: f32, menu: bool) {
        self.menu = menu && !self.song_updated;
        let active = if self.song_updated {
            delta.is_finite() && delta > 0.0
        } else {
            menu
        };
        self.target = requested
            .filter(|_| active)
            .map(host_ui::Settings::supported_target_fps);
        self.song_updated = false;
    }

    fn scale(&self) -> f32 {
        self.target.map_or(1.0, |rate| 30.0 / rate as f32)
    }

    fn period(&self) -> u64 {
        // The 60 setting keeps the host's original 59.83 Hz; other settings keep the same time
        // ratio.
        self.target.map_or(FRAME_TICKS, |rate| {
            (FRAME_TICKS * 60).div_ceil(u64::from(rate))
        })
    }

    // Convert only when the movement function consumes the step. Character tasks change speed
    // temporarily, so a scaled value must not be left in the heap when switching frame rate. PC
    // is the basic-block entry recorded by the recompiler.
    pub(super) fn read(&self, pc: u32, lr: u32, address: u32, value: u32) -> u32 {
        // 0x248468 subtracts the -34 ms sampled track coordinate from song time. Only here
        // replace the original one-frame lookahead with one frame at the high frame rate,
        // without changing judgment timing or custom compensation.
        if address == INPUT_REVISE
            && pc == TRACK_SAMPLE_PC
            && value == (-0.034f32).to_bits()
            && !self.menu
        {
            if let Some(fps) = self.target {
                return (-1.0 / fps as f32).to_bits();
            }
        }
        if let Some(actor) = self.room.actor {
            let offset = address.wrapping_sub(actor);
            // The in-place turn at the end point (returns 0x207584) runs only on a full update
            // and must not be slowed again.
            let walking = matches!((pc, offset), (0x207CAC..=0x207ED0, 0x5c));
            let turning = matches!((pc, lr, offset), (0x280260, 0x2073D0 | 0x207418, 0x60));
            if walking || turning {
                return (f32::from_bits(value) * self.scale()).to_bits();
            }
        }
        self.literal(address, value)
    }

    // Replace only the specified constant reads; do not write to the read-only code segment, and
    // do not change judgment windows, input compensation or BPM.
    pub(super) fn literal(&self, address: u32, value: u32) -> u32 {
        let Some(fps) = self.target else {
            return value;
        };
        // 0x112E08/0x112E84 compare ++counter > threshold only after the first press. What is
        // scaled is the wait count (threshold + 1), not the first press, release or in-song input.
        if self.menu && matches!((address, value), (REPEAT_DELAY, 18) | (REPEAT_INTERVAL, 2)) {
            return (value + 1) * (fps / 30) - 1;
        }
        let original = f32::from_bits(value);
        match address {
            // Actions 0x2B/0x2C pass the displacement vector directly and do not read the task's
            // velocity field.
            0x0020_7298 | 0x0020_72A8 if self.room.actor.is_some() => original * self.scale(),
            LAYOUT_RATE if original == 30.0 => original * self.scale(),
            MIN_STEP if original == 1.0 / 30.0 => original * self.scale(),
            // The room's two axes share an angle increment. Scale only the integration step;
            // leave the dead zone, direction bits and angle limit unchanged.
            ROOM_TURN if original == 0.025 => original * self.scale(),
            // Follow and recenter remove a fixed fraction of the remaining distance each step;
            // preserve that ratio when scaling for time.
            ROOM_FOLLOW if original == 0.1 => 1.0 - (1.0 - original).powf(self.scale()),
            ROOM_RESET if original == 0.7 => original.powf(self.scale()),
            _ => return value,
        }
        .to_bits()
    }
}

impl Engine {
    pub(super) fn frame_rate_hook(&mut self, address: u32) -> bool {
        let rate = &mut self.frame_rate;
        match address {
            0x003B_A454 => rate.song_updated = true,
            0x0010_77B0 => {
                let requested = self.panels.as_ref().and_then(|p| p.target_fps());
                let delta = if rate.song_updated && requested.is_some() {
                    f32::from_bits(self.memory.read_u32(address, SONG_DELTA))
                } else {
                    0.0
                };
                let previous = rate.target;
                let widget = if requested.is_some() && !rate.song_updated {
                    active_widget(&self.memory)
                } else {
                    None
                };
                let menu = widget.is_some();
                rate.begin(requested, delta, menu);
                rate.room
                    .advance(rate.target.filter(|_| widget == Some(ROOM_BG)));
                if rate.target != previous {
                    if !rate.literals_routed {
                        // Route the page holding the constants through the host read32; other
                        // pages keep direct reads.
                        self.memory.slow_reads_at(LAYOUT_RATE, 4);
                        self.memory.slow_reads_at(MIN_STEP, 4);
                        self.memory.slow_reads_at(INPUT_REVISE, 4);
                        self.memory
                            .slow_reads_at(ROOM_FOLLOW, ROOM_TURN - ROOM_FOLLOW + 4);
                        self.memory.slow_reads_at(REPEAT_DELAY, 8);
                        self.memory.slow_reads_at(0x0020_7298, 20);
                        rate.literals_routed = true;
                    }
                    self.kernel.set_display_ticks(rate.period());
                    self.pace_next = None;
                    if env_flag!("MIRAI_VIDEO_LOG") {
                        eprintln!(
                            "video: f{} native={} scale={} menu={menu}",
                            self.kernel.frames,
                            rate.target.unwrap_or(30),
                            rate.scale()
                        );
                    }
                }
            }
            // The title library saves and restores temporary register r12, used only to retrieve
            // this frame's ratio.
            0x0010_DB80 | 0x0032_D608 => self.ctx.r[12] = rate.scale().to_bits(),
            0x003D_A610 | 0x0020_769C | 0x0012_A154 | 0x0011_FFBC => {
                if address == 0x0020_769C && rate.room.active {
                    let actor = self.ctx.r[0];
                    rate.room.actor = Some(actor);
                    self.memory.slow_reads_at(actor.wrapping_add(0x5c), 4);
                    self.memory.slow_reads_at(actor.wrapping_add(0x60), 4);
                }
                self.ctx.r[12] = if rate.room.extra { 0 } else { 1.0f32.to_bits() };
            }
            0x0041_66B4 => {
                if rate.target.is_some() {
                    // At both call sites r4 is the current animation controller; +0x54 points to
                    // the CANM.
                    let resource = self
                        .memory
                        .read_u32(address, self.ctx.r[4].wrapping_add(0x54));
                    let time = f32::from_bits(self.vfp[0]);
                    let sample = super::camera::sample(&self.memory, resource, time);
                    if env_flag!("MIRAI_CAMERA_LOG") && sample != time && time.is_finite() {
                        eprintln!(
                            "camera: f{} resource={resource:#010x} time={time} sample={sample}",
                            self.kernel.frames
                        );
                    }
                    self.vfp[0] = sample.to_bits();
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_actions_and_eye_stages_keep_the_original_cadence() {
        for fps in [60, 90, 120] {
            let mut clock = RoomClock::default();
            let mut ticks = Vec::new();
            for frame in 0..fps * 6 {
                clock.advance(Some(fps));
                if !clock.extra {
                    ticks.push(frame);
                }
            }
            assert_eq!(ticks.len(), 180);
            assert_eq!(ticks[90] - ticks[0], 3 * fps);
            assert!(ticks.windows(2).all(|pair| pair[1] - pair[0] == fps / 30));
        }
    }

    #[test]
    fn room_motion_scales_at_use_and_resets_on_exit() {
        let mut rate = FrameRate::default();
        let mut ticks = 0;
        let mut elapsed = 0;
        let actor = 0x893_7ae0;
        for fps in [60, 90, 120, 120, 90, 60, 60, 120] {
            rate.begin(Some(fps), 0.0, true);
            rate.room.advance(rate.target);
            elapsed += 360u32 / fps;
            ticks += u32::from(!rate.room.extra);
            assert_eq!(ticks, elapsed.div_ceil(12));
            assert_eq!(rate.room.actor, None);
            rate.room.actor = Some(actor);
            for (pc, offset, speed) in [
                (0x207d40, 0x5c, 0.064f32),
                (0x207d5c, 0x5c, 0.02),
                (0x207da4, 0x5c, 0.252),
                (0x280260, 0x60, 4.0),
            ] {
                let raw = speed.to_bits();
                let step = f32::from_bits(rate.read(pc, 0x207418, actor + offset, raw));
                assert!((step * (fps / 30) as f32 - speed).abs() < 1e-6);
                assert_eq!(rate.read(pc, 0x207418, actor + offset + 8, raw), raw);
                assert_eq!(rate.read(0x207308, 0, actor + offset, raw), raw);
            }
            let angle = 4.0f32.to_bits();
            assert_eq!(rate.read(0x280260, 0x207584, actor + 0x60, angle), angle);
            assert_eq!(
                rate.read(0x280260, 0x2073D0, actor + 0x60, angle),
                (4.0 * rate.scale()).to_bits()
            );
        }
        rate.room.advance(None);
        assert!(!rate.room.active && !rate.room.extra);
        assert_eq!(
            rate.read(0x207d40, 0, actor + 0x5c, 0.064f32.to_bits()),
            0.064f32.to_bits()
        );
    }

    #[test]
    fn menus_require_a_live_instance_and_matching_name() {
        for (address, name) in MENU_WIDGETS {
            let mut memory = Memory::new();
            let mut page = vec![0; 4096];
            let start = (address & 4095) as usize + 16;
            page[start..start + name.len()].copy_from_slice(name);
            memory.map("widget", address & !4095, page, true);
            assert_eq!(active_widget(&memory), None);
            memory.write_u32(0, address, address + 0x40);
            assert_eq!(active_widget(&memory), Some(address));
            memory.write_u32(0, address + 16, 0);
            assert_eq!(active_widget(&memory), None);
        }
    }

    #[test]
    fn room_camera_keeps_the_same_turn_and_decay_per_original_tick() {
        for fps in [30, 60, 90, 120] {
            let mut rate = FrameRate::default();
            rate.begin((fps != 30).then_some(fps), 0.0, true);
            let read = |addr, v: f32| f32::from_bits(rate.literal(addr, v.to_bits()));
            let steps = (fps / 30) as i32;
            assert!((read(ROOM_TURN, 0.025) * steps as f32 - 0.025).abs() < 1e-6);
            assert!(((1.0 - read(ROOM_FOLLOW, 0.1)).powi(steps) - 0.9).abs() < 1e-6);
            assert!((read(ROOM_RESET, 0.7).powi(steps) - 0.7).abs() < 1e-6);
            assert_eq!(read(ROOM_TURN + 4, 30.0), 30.0);
            assert_eq!(read(ROOM_TURN, 1.0), 1.0);
        }
    }

    #[test]
    fn track_looks_ahead_one_frame_only_during_high_rate_play() {
        let mut rate = FrameRate::default();
        let original = (-0.034f32).to_bits();
        let sample = |rate: &FrameRate| rate.read(TRACK_SAMPLE_PC, 0, INPUT_REVISE, original);
        for fps in [60, 90, 120] {
            rate.begin(Some(fps), 0.0, true);
            assert_eq!(sample(&rate), original);
            rate.song_updated = true;
            rate.begin(Some(fps), 0.016, false);
            assert_eq!(f32::from_bits(sample(&rate)), -1.0 / fps as f32);
            assert_eq!(rate.read(0, 0, INPUT_REVISE, original), original);
            let custom = (-0.02f32).to_bits();
            assert_eq!(rate.read(TRACK_SAMPLE_PC, 0, INPUT_REVISE, custom), custom);
            rate.song_updated = true;
            rate.begin(Some(fps), 0.0, false);
            assert_eq!(sample(&rate), original);
            rate.song_updated = true;
            rate.begin(None, 0.033, false);
            assert_eq!(sample(&rate), original);
        }
    }

    #[test]
    fn repeat_waits_scale_only_in_active_menus() {
        for fps in [60, 90, 120] {
            let mut rate = FrameRate::default();
            for (request, song, menu, factor) in [
                (Some(fps), false, true, fps / 30),
                (Some(fps), true, true, 1),
                (Some(fps), false, false, 1),
                (None, false, true, 1),
            ] {
                rate.song_updated = song;
                rate.begin(request, 0.016, menu);
                assert_eq!(rate.literal(REPEAT_DELAY, 18) + 1, 19 * factor);
                assert_eq!(rate.literal(REPEAT_INTERVAL, 2) + 1, 3 * factor);
                assert_eq!(rate.literal(REPEAT_INTERVAL, 0), 0);
                assert_eq!(rate.literal(REPEAT_INTERVAL + 4, 7), 7);
            }
        }
    }

    #[test]
    fn menu_does_not_override_pause_or_disable() {
        let mut rate = FrameRate::default();
        rate.begin(Some(90), 0.0, true);
        assert_eq!(rate.target, Some(90));
        rate.song_updated = true;
        rate.begin(Some(90), 0.0, true);
        assert_eq!(rate.target, None);
        rate.begin(None, 0.0, true);
        assert_eq!(rate.target, None);
    }

    #[test]
    fn outside_menus_only_active_song_ticks_allow_shorter_waits() {
        let mut rate = FrameRate::default();
        for (request, updated, delta, expected) in [
            (None, true, 0.033, None),
            (Some(60), false, 0.033, None),
            (Some(60), true, 0.033, Some(60)),
            (Some(90), true, 0.016, Some(90)),
            (Some(120), true, 0.0, None),
            (Some(120), true, f32::NAN, None),
            (Some(120), true, 0.016, Some(120)),
        ] {
            rate.song_updated = updated;
            rate.begin(request, delta, false);
            assert_eq!(rate.target, expected);
            assert!(!rate.song_updated);
            let step = rate.scale();
            assert!((step * expected.unwrap_or(30) as f32 - 30.0).abs() < 0.001);
            assert_eq!(
                rate.literal(LAYOUT_RATE, 30f32.to_bits()),
                (30.0 * step).to_bits()
            );
            assert_eq!(
                rate.literal(MIN_STEP, (1.0f32 / 30.0).to_bits()),
                ((1.0f32 / 30.0) * step).to_bits()
            );
            assert_eq!(rate.literal(SONG_DELTA, 123), 123);
            assert_eq!(rate.literal(LAYOUT_RATE, 123), 123);
            if let Some(fps) = expected {
                assert!(rate.period().abs_diff(FRAME_TICKS * 60 / u64::from(fps)) <= 1);
            } else {
                assert_eq!(rate.period(), FRAME_TICKS);
            }
        }
        rate.begin(Some(120), 0.016, false);
        assert_eq!(rate.target, None);
    }
}
