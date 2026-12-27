//! The Japanese version's rhythm-game scene has its own song clock, advancing the chart by
//! elapsed microseconds. Keep that clock, shorten the frame interval, and scale the per-frame
//! animation and menu operations accordingly.

use super::Engine;
use crate::kernel::FRAME_TICKS;

const SONG_DELTA: u32 = 0x004D_CC24;
const INPUT_REVISE: u32 = 0x004D_C810;
const TRACK_SAMPLE_PC: u32 = 0x0024_83F8;
const LAYOUT_RATE: u32 = 0x002E_CE5C;
const MIN_STEP: u32 = 0x003A_5C3C;
const ROOM_TURN: u32 = 0x001C_E6CC;
const ROOM_FOLLOW: u32 = 0x001C_E6C0;
const ROOM_RESET: u32 = 0x001C_E6C4;
const TRACKING_X: u32 = 0x001C_C6B4;
const TRACKING_Y: u32 = 0x001C_C6B8;
const TRACKING_DECAY: u32 = 0x001C_C6F8;
const COSTUME_X: u32 = 0x001D_A518;
const COSTUME_Y: u32 = 0x001D_A51C;
const COSTUME_DECAY: u32 = 0x001D_A548;
const REPEAT_DELAY: u32 = 0x0082_F1F4;
const REPEAT_INTERVAL: u32 = 0x0082_F1F8;

// One round of the original logic splits into 12 parts; at 60/90/120 each refresh runs 6/4/3
// parts respectively. Keep the remainder across rate changes. All character and eye updates
// share the round's decision, so timing must not count calls.
#[derive(Default)]
struct LogicClock {
    remaining: u32,
    active: bool,
    extra: bool,
    actor: Option<u32>,
    marquee: Option<u32>,
    blink_timer: Option<u32>,
}

impl LogicClock {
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
        self.marquee = None;
        self.blink_timer = None;
    }
}

#[derive(Default)]
pub(super) struct FrameRate {
    song_updated: bool,
    menu: bool,
    target: Option<u32>,
    literals_routed: bool,
    logic: LogicClock,
    movie_due: Option<(u32, u64)>,
}

impl FrameRate {
    // A gallery update can miss a refresh while a decoded frame is being
    // presented. Carry its deadline forward instead of counting callbacks.
    fn movie_ready(&mut self, frame: u64) -> bool {
        let Some(fps) = self.target else {
            self.movie_due = None;
            return true;
        };
        let period = u64::from(fps / 30);
        let due = match self.movie_due {
            Some((last, due)) if last == fps && frame <= due + period => due,
            _ => frame,
        };
        if frame < due {
            return false;
        }
        self.movie_due = Some((fps, due + period));
        true
    }

    // Confirm on every main-loop pass that the song task is still running; a stale non-zero
    // value in memory is not enough.
    fn begin(&mut self, requested: Option<u32>, delta: f32) {
        // Presentation is opt-out, not tied to particular task or widget lifetimes.
        // Only a song that has stopped advancing requires the original wait.
        self.menu = !self.song_updated;
        self.target = requested
            .filter(|_| self.menu || (delta.is_finite() && delta > 0.0))
            .map(host_ui::Settings::supported_target_fps);
        self.logic.advance(self.target);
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
        // Both costume and shop controllers decrement before testing the counter.
        // Compensate only when the branch runs; leave the random reset intact.
        if self.logic.extra && self.logic.blink_timer == Some(address) && value <= 90 {
            return value.max(1) + 1;
        }
        // Cancel the extra increment only. The preceding read at 0x39AAB8
        // selects the first visible character and must see the actual count.
        if self.logic.extra && self.logic.marquee == Some(address) && pc == 0x0039_ABB4 {
            return value.wrapping_sub(1);
        }
        // The player's backing panels hold a pose across frames 6..34. Fractional
        // samples beyond 33 blend into the exit stretch before the loop restarts.
        if address == LAYOUT_RATE && lr == 0x0039_A6C8 && value == 30.0f32.to_bits() {
            return if self.logic.extra { 0 } else { value };
        }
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
        if let Some(actor) = self.logic.actor {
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
            0x0020_7298 | 0x0020_72A8 if self.logic.actor.is_some() => original * self.scale(),
            LAYOUT_RATE if original == 30.0 => original * self.scale(),
            MIN_STEP if original == 1.0 / 30.0 => original * self.scale(),
            // The room's two axes share an angle increment. Scale only the integration step;
            // leave the dead zone, direction bits and angle limit unchanged.
            ROOM_TURN if original == 0.025 => original * self.scale(),
            TRACKING_X | COSTUME_X if original == 0.03 => original * self.scale(),
            TRACKING_Y | COSTUME_Y if original == 0.003 => original * self.scale(),
            TRACKING_DECAY | COSTUME_DECAY if original == 0.2 => {
                1.0 - (1.0 - original).powf(self.scale())
            }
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
                let requested = match &self.panels {
                    Some(panels) => panels.target_fps(),
                    // Scripted regression runs should exercise the same clocks without
                    // opening a window or reading the player's personal configuration.
                    None => env_text!("MIRAI_HEADLESS_FPS")
                        .and_then(|value| value.parse::<u32>().ok())
                        .filter(|fps| matches!(fps, 60 | 90 | 120)),
                };
                let delta = if rate.song_updated && requested.is_some() {
                    f32::from_bits(self.memory.read_u32(address, SONG_DELTA))
                } else {
                    0.0
                };
                let previous = rate.target;
                rate.begin(requested, delta);
                let menu = rate.menu;
                if rate.target != previous {
                    if !rate.literals_routed {
                        // Route the page holding the constants through the host read32; other
                        // pages keep direct reads.
                        self.memory.slow_reads_at(LAYOUT_RATE, 4);
                        self.memory.slow_reads_at(MIN_STEP, 4);
                        self.memory.slow_reads_at(INPUT_REVISE, 4);
                        self.memory
                            .slow_reads_at(ROOM_FOLLOW, ROOM_TURN - ROOM_FOLLOW + 4);
                        self.memory
                            .slow_reads_at(TRACKING_X, TRACKING_DECAY - TRACKING_X + 4);
                        self.memory
                            .slow_reads_at(COSTUME_X, COSTUME_DECAY - COSTUME_X + 4);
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
            0x0010_DB80 | 0x0032_D608 | 0x002E_7310 => self.ctx.r[12] = rate.scale().to_bits(),
            controller @ (0x001D_9728 | 0x003D_2770) => {
                if rate.logic.active {
                    let offset = if controller == 0x003D_2770 {
                        0xfc
                    } else {
                        0x1580
                    };
                    let timer = self.ctx.r[0].wrapping_add(offset);
                    rate.logic.blink_timer = Some(timer);
                    self.memory.slow_reads_at(timer, 4);
                }
            }
            0x0039_A4A0 => {
                if rate.logic.active {
                    let counter = self.ctx.r[0].wrapping_add(0x874);
                    rate.logic.marquee = Some(counter);
                    self.memory.slow_reads_at(counter, 4);
                }
            }
            0x0039_9624 => {
                self.ctx.r[12] = if rate.movie_ready(self.kernel.frames) {
                    1.0f32.to_bits()
                } else {
                    0
                };
            }
            0x003D_A610 | 0x0020_769C | 0x0012_A154 | 0x0011_FFBC => {
                if address == 0x0020_769C && rate.logic.active {
                    let actor = self.ctx.r[0];
                    rate.logic.actor = Some(actor);
                    self.memory.slow_reads_at(actor.wrapping_add(0x5c), 4);
                    self.memory.slow_reads_at(actor.wrapping_add(0x60), 4);
                }
                self.ctx.r[12] = if rate.logic.extra {
                    0
                } else {
                    1.0f32.to_bits()
                };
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
            let mut clock = LogicClock::default();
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
            rate.begin(Some(fps), 0.0);

            elapsed += 360u32 / fps;
            ticks += u32::from(!rate.logic.extra);
            assert_eq!(ticks, elapsed.div_ceil(12));
            assert_eq!(rate.logic.actor, None);
            rate.logic.actor = Some(actor);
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
        rate.begin(None, 0.0);
        assert!(!rate.logic.active && !rate.logic.extra);
        assert_eq!(
            rate.read(0x207d40, 0, actor + 0x5c, 0.064f32.to_bits()),
            0.064f32.to_bits()
        );
    }

    #[test]
    fn every_non_song_pass_shares_presentation_and_logic_clocks() {
        for fps in [60, 90, 120] {
            let mut rate = FrameRate::default();
            let mut decisions = 0;
            for _ in 0..fps {
                rate.begin(Some(fps), 0.0);
                assert_eq!(rate.target, Some(fps));
                assert!(rate.logic.active);
                decisions += u32::from(!rate.logic.extra);
            }
            assert_eq!(decisions, 30);
            rate.begin(None, 0.0);
            assert!(!rate.logic.active && !rate.logic.extra);
        }
    }

    #[test]
    fn movie_clock_keeps_deadlines_across_missed_refreshes() {
        let mut rate = FrameRate::default();
        for fps in [60, 90, 120] {
            rate.begin(Some(fps), 0.0);
            let period = u64::from(fps / 30);
            assert!(rate.movie_ready(0));
            assert!(!rate.movie_ready(1));
            assert!(rate.movie_ready(period + 1));
            assert!(rate.movie_ready(period * 2));
            assert!(rate.movie_ready(1000));
            assert!(!rate.movie_ready(1001));
        }
        rate.begin(None, 0.0);
        assert!(rate.movie_ready(1001));
    }

    #[test]
    fn marquee_advances_only_thirty_times_per_second() {
        for fps in [60, 90, 120] {
            let mut rate = FrameRate::default();
            let mut count = 0;
            for _ in 0..fps {
                rate.begin(Some(fps), 0.0);
                rate.logic.marquee = Some(0x1874);
                assert_eq!(rate.read(0x39AAB8, 0, 0x1874, count), count);
                assert_eq!(rate.read(0x39ABB4, 0, 0x1878, count), count);
                count = rate.read(0x39ABB4, 0, 0x1874, count).wrapping_add(1);
            }
            assert_eq!(count, 30);
        }
    }

    #[test]
    fn player_panels_only_sample_whole_frames_without_scaling_text() {
        for fps in [60, 90, 120] {
            let mut rate = FrameRate::default();
            let mut samples = 0;
            for _ in 0..fps {
                rate.begin(Some(fps), 0.0);
                let layout =
                    |lr| f32::from_bits(rate.read(0x2ECBF0, lr, LAYOUT_RATE, 30f32.to_bits()));
                assert_eq!(layout(0), 30.0 * rate.scale());
                let panel = layout(0x0039_A6C8);
                assert!(panel == 0.0 || panel == 30.0);
                samples += u32::from(panel != 0.0);
                assert_eq!(rate.literal(0x0039_B1F0, 1f32.to_bits()), 1f32.to_bits());
            }
            assert_eq!(samples, 30);
        }
    }

    #[test]
    fn room_camera_keeps_the_same_turn_and_decay_per_original_tick() {
        for fps in [30, 60, 90, 120] {
            let mut rate = FrameRate::default();
            rate.begin((fps != 30).then_some(fps), 0.0);
            let read = |addr, v: f32| f32::from_bits(rate.literal(addr, v.to_bits()));
            let steps = (fps / 30) as i32;
            assert!((read(ROOM_TURN, 0.025) * steps as f32 - 0.025).abs() < 1e-6);
            assert!(((1.0 - read(ROOM_FOLLOW, 0.1)).powi(steps) - 0.9).abs() < 1e-6);
            assert!((read(ROOM_RESET, 0.7).powi(steps) - 0.7).abs() < 1e-6);
            assert_eq!(read(ROOM_TURN + 4, 30.0), 30.0);
            assert_eq!(read(ROOM_TURN, 1.0), 1.0);
            for (address, value) in [
                (TRACKING_X, 0.03),
                (TRACKING_Y, 0.003),
                (COSTUME_X, 0.03),
                (COSTUME_Y, 0.003),
            ] {
                assert!((read(address, value) * steps as f32 - value).abs() < 1e-6);
            }
            assert!(((1.0 - read(TRACKING_DECAY, 0.2)).powi(steps) - 0.8).abs() < 1e-6);
            assert_eq!(read(TRACKING_DECAY, 0.2), read(COSTUME_DECAY, 0.2));
        }
    }

    #[test]
    fn track_looks_ahead_one_frame_only_during_high_rate_play() {
        let mut rate = FrameRate::default();
        let original = (-0.034f32).to_bits();
        let sample = |rate: &FrameRate| rate.read(TRACK_SAMPLE_PC, 0, INPUT_REVISE, original);
        for fps in [60, 90, 120] {
            rate.begin(Some(fps), 0.0);
            assert_eq!(sample(&rate), original);
            rate.song_updated = true;
            rate.begin(Some(fps), 0.016);
            assert_eq!(f32::from_bits(sample(&rate)), -1.0 / fps as f32);
            assert_eq!(rate.read(0, 0, INPUT_REVISE, original), original);
            let custom = (-0.02f32).to_bits();
            assert_eq!(rate.read(TRACK_SAMPLE_PC, 0, INPUT_REVISE, custom), custom);
            rate.song_updated = true;
            rate.begin(Some(fps), 0.0);
            assert_eq!(sample(&rate), original);
            rate.song_updated = true;
            rate.begin(None, 0.033);
            assert_eq!(sample(&rate), original);
        }
    }

    #[test]
    fn repeat_waits_scale_only_in_active_menus() {
        for fps in [60, 90, 120] {
            let mut rate = FrameRate::default();
            for (request, song, factor) in [
                (Some(fps), false, fps / 30),
                (Some(fps), true, 1),
                (None, false, 1),
            ] {
                rate.song_updated = song;
                rate.begin(request, 0.016);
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
        rate.begin(Some(90), 0.0);
        assert_eq!(rate.target, Some(90));
        rate.song_updated = true;
        rate.begin(Some(90), 0.0);
        assert_eq!(rate.target, None);
        rate.begin(None, 0.0);
        assert_eq!(rate.target, None);
    }

    #[test]
    fn only_a_stalled_song_or_disabled_setting_restores_the_original_wait() {
        let mut rate = FrameRate::default();
        for (request, updated, delta, expected) in [
            (None, true, 0.033, None),
            (Some(60), false, 0.033, Some(60)),
            (Some(60), true, 0.033, Some(60)),
            (Some(90), true, 0.016, Some(90)),
            (Some(120), true, 0.0, None),
            (Some(120), true, f32::NAN, None),
            (Some(120), true, 0.016, Some(120)),
        ] {
            rate.song_updated = updated;
            rate.begin(request, delta);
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
        rate.begin(Some(120), 0.016);
        assert_eq!(rate.target, Some(120));
    }
}
