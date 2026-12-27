//! Plays the DSP's stereo frames on the output device the settings choose.
//!
//! `AudioConfig::device` names the device; `None` or a blank name is the system default.
//! `AudioConfig::buffer_frames` is the queue target in video frames (60 Hz).
//! `MIRAI_AUDIO_LATENCY_MS`, when set, overrides the setting with an explicit latency.
//!
//! The host paces the picture with device consumption progress. The callback resamples only by
//! the ratio of the two clocks; it no longer changes pitch to correct level fluctuations caused
//! by per-frame burst writes.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use super::SAMPLE_RATE as SOURCE_RATE;

#[cfg(windows)]
mod wasapi;

/// The settings page uses video frames; the mixer produces one block every 160 samples.
const MIN_LATENCY_MS: f64 = 1000.0 / 60.0;
/// How much audio may sit between the DSP and the sound card. A rhythm game needs
/// the picture and the beat close together; a quarter second of slack is audible. This
/// caps both the queue target the settings ask for and the queue `push` lets grow.
const MAX_LATENCY_MS: f64 = 120.0;
const MAX_FRAMES: usize = (SOURCE_RATE * MAX_LATENCY_MS / 1000.0) as usize;
const BLOCK_MS: f64 = 160_000.0 / SOURCE_RATE;

/// The user-facing name of a device, when the backend can report one. cpal 0.18 exposes it
/// through `description()`; a device whose backend cannot describe it is skipped when
/// matching by name.
fn device_name(device: &cpal::Device) -> Option<String> {
    device
        .description()
        .ok()
        .map(|description| description.name().to_string())
}

/// Resolves the configured device: `None` or a blank name picks the system default, any
/// other name is matched exactly (after trimming) against the names the host enumerates.
/// The name comes back with the device so errors and the start log can report which device
/// is meant; a missing name lists the output devices that do exist.
fn select_output_device(
    host: &cpal::Host,
    requested: Option<&str>,
) -> Result<(cpal::Device, String), String> {
    let wanted = requested.map(str::trim).filter(|name| !name.is_empty());
    if let Some(wanted) = wanted {
        let devices = host
            .output_devices()
            .map_err(|error| format!("list output devices: {error}"))?;
        let mut available = Vec::new();
        for device in devices {
            let Some(name) = device_name(&device) else {
                continue;
            };
            if name.trim() == wanted {
                return Ok((device, name));
            }
            available.push(name);
        }
        let listed = if available.is_empty() {
            "none".to_string()
        } else {
            available.join(", ")
        };
        return Err(format!(
            "output device {wanted:?} not found; available output devices: {listed}"
        ));
    }
    let device = host
        .default_output_device()
        .ok_or_else(|| "no default output device".to_string())?;
    let name = device_name(&device).unwrap_or_else(|| "default output device".to_string());
    Ok((device, name))
}

/// `MIRAI_AUDIO_LATENCY_MS`, when it parses as a non-negative number: an explicit override
/// of the queue target, so a measurement can pin the latency whatever `buffer_frames` says.
fn latency_override() -> Option<f64> {
    std::env::var("MIRAI_AUDIO_LATENCY_MS")
        .ok()
        .and_then(|text| text.parse::<f64>().ok())
        .filter(|value| *value >= 0.0)
}

/// Turns `buffer_frames` (video frames at 60 Hz) into
/// the queue target: `(latency_ms, target_frames)`.
///
/// `buffer_frames` clamps to one video frame ..= `MAX_LATENCY_MS`; zero asks for the
/// minimum rather than an empty queue. `MIRAI_AUDIO_LATENCY_MS` wins when set and keeps
/// the old range 0 ..= `MAX_LATENCY_MS`; the target never drops below one source frame.
fn queue_target(buffer_frames: u32, override_ms: Option<f64>) -> (f64, f64) {
    let latency_ms = match override_ms.filter(|value| *value >= 0.0) {
        Some(ms) => ms.clamp(0.0, MAX_LATENCY_MS),
        None => {
            let frames = buffer_frames.max(1) as f64;
            (frames * 1000.0 / 60.0).clamp(MIN_LATENCY_MS, MAX_LATENCY_MS)
        }
    };
    let target_frames = (SOURCE_RATE * latency_ms / 1000.0).max(1.0);
    (latency_ms, target_frames)
}

#[derive(Default)]
struct Queue {
    samples: VecDeque<[i16; 2]>,
    last_callback: Option<Instant>,
    period_ms: f64,
    device_ms: f64,
    device_empty: u64,
    started: bool,
    phase: f64,
    hold: [f32; 2],
    hold_gain: f32,
    played: u64,
    starved: u64,
    pushed: u64,
    dropped: u64,
    min_fill: Option<usize>,
    ahead_sum: usize,
    batches: usize,
}

impl Queue {
    fn push(&mut self, frames: &[[i16; 2]]) {
        let excess = (self.samples.len() + frames.len()).saturating_sub(MAX_FRAMES);
        let old = excess.min(self.samples.len());
        self.samples.drain(..old);
        self.dropped += excess as u64;
        self.pushed += frames.len() as u64;
        self.ahead_sum += self.samples.len();
        self.batches += 1;
        self.samples.extend(&frames[excess - old..]);
    }

    fn render(&mut self, data: &mut [f32], step: f64, target: f64) {
        let frames = data.len() / 2;
        if !self.started {
            // Interpolation needs to read the next sample too. The device may take more frames
            // in one call than requested.
            let needed = (frames as f64 * step).ceil() as usize + 1;
            let prefill = (target.ceil() as usize).max(needed).min(MAX_FRAMES);
            if self.samples.len() < prefill {
                data.fill(0.0);
                return;
            }
            self.started = true;
        }
        let fill = self.samples.len();
        self.min_fill = Some(self.min_fill.map_or(fill, |min| min.min(fill)));
        let mut missing = 0;
        for frame in data.as_chunks_mut::<2>().0 {
            while self.phase >= 1.0 {
                self.samples.pop_front();
                self.phase -= 1.0;
            }
            if self.samples.len() < 2 {
                // On starvation, fade out without advancing the playback position again.
                *frame = self.hold.map(|v| v * self.hold_gain);
                self.hold_gain = (self.hold_gain - 0.015).max(0.0);
                missing += 1;
                continue;
            }
            let a = self.samples[0];
            let b = self.samples[1];
            *frame = std::array::from_fn(|i| {
                let left = a[i] as f32;
                (left + (b[i] as f32 - left) * self.phase as f32) / 32768.0
            });
            self.hold = *frame;
            self.hold_gain = 1.0;
            self.phase += step;
        }
        self.starved += missing * 2;
        self.played += data.len() as u64 - missing * 2;
    }

    /// Reconstruct continuous time from the callback's stepped reading. When the next callback
    /// takes a batch of samples, the queue shrinks by one period and the time since the last
    /// callback also returns to zero, so a whole batch does not jump.
    fn wait_ms(&self, now: Instant, target: f64, remainder: f64) -> f64 {
        let Some(last) = self.last_callback else {
            return 0.0;
        };
        let period = self.period_ms;
        let elapsed = now.saturating_duration_since(last).as_secs_f64() * 1000.0;
        let fill = (self.samples.len() as f64 - self.phase) * 1000.0 / SOURCE_RATE;
        if !self.started {
            // Do not sleep before the prefill is satisfied, or a large-buffer device may never
            // get its first batch.
            return (fill - target.max(period + BLOCK_MS)).max(0.0);
        }
        // Use the queue after this callback ends as the baseline, leaving margin for a mix
        // block committed at the end of the period. Higher buffer settings also need room for
        // the next video frame; otherwise the queue hits the hard cap first and throttling stops
        // working.
        let reserve = target
            .max(period + 1.5 * BLOCK_MS)
            .min((MAX_LATENCY_MS - MIN_LATENCY_MS - BLOCK_MS - period).max(0.0));
        (fill + remainder - elapsed.min(period) - reserve).max(0.0)
    }
}

enum Backend {
    Cpal {
        _stream: cpal::Stream,
    },
    #[cfg(windows)]
    Shared(wasapi::Stream),
}

pub struct Output {
    backend: Backend,
    queue: Arc<Mutex<Queue>>,
    target_ms: f64,
    last_warning: Option<Instant>,
}

impl Output {
    /// Match the names offered in settings to the names `select_output_device` accepts.
    pub fn device_names() -> Result<Vec<String>, String> {
        let devices = cpal::default_host()
            .output_devices()
            .map_err(|e| e.to_string())?;
        let mut names: Vec<_> = devices.filter_map(|device| device_name(&device)).collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// Opens the device the settings choose and starts playing silence.
    ///
    /// `settings.device` selects a named output device (`None` or blank for the system
    /// default); `settings.buffer_frames` sets the queue target in video frames. The
    /// format has to be f32 stereo, whatever the device.
    pub fn start(settings: &crate::config::AudioConfig, fallback: bool) -> Result<Output, String> {
        let host = cpal::default_host();
        let (device, device_name) = select_output_device(&host, settings.device.as_deref())?;
        let supported = device
            .default_output_config()
            .map_err(|error| format!("output config for {device_name:?}: {error}"))?;
        if supported.sample_format() != cpal::SampleFormat::F32 {
            return Err(format!(
                "output device {device_name:?} is {:?}, only f32 is supported yet",
                supported.sample_format()
            ));
        }
        let config: cpal::StreamConfig = supported.config();
        let rate = config.sample_rate as f64;
        let channels = config.channels as usize;
        if channels != 2 {
            return Err(format!(
                "output device {device_name:?} has {channels} channels, stereo is required"
            ));
        }
        let override_ms = latency_override();
        let (latency_ms, target_frames) = queue_target(settings.buffer_frames, override_ms);
        let queue = Arc::new(Mutex::new(Queue {
            samples: VecDeque::with_capacity(MAX_FRAMES),
            ..Queue::default()
        }));
        let open_cpal = || Self::open_cpal(&device, &queue, config, target_frames);
        #[cfg(windows)]
        let backend = if !fallback && std::env::var_os("MIRAI_AUDIO_CPAL").is_none() {
            match wasapi::Stream::start(
                device.clone(),
                config.sample_rate,
                queue.clone(),
                target_frames,
            ) {
                Ok(stream) => Backend::Shared(stream),
                Err(error) => {
                    eprintln!("audio: low-latency WASAPI unavailable ({error}), using CPAL");
                    open_cpal()?
                }
            }
        } else {
            open_cpal()?
        };
        #[cfg(not(windows))]
        let backend = {
            let _ = fallback;
            open_cpal()?
        };
        let source = if override_ms.is_some() {
            "MIRAI_AUDIO_LATENCY_MS".to_owned()
        } else {
            format!("buffer_frames {}", settings.buffer_frames)
        };
        eprintln!("audio: playing on {device_name:?} at {rate} Hz, {channels} channels, {latency_ms:.1} ms target ({source})");
        Ok(Output {
            backend,
            queue,
            target_ms: latency_ms,
            last_warning: None,
        })
    }

    pub fn needs_fallback(&self) -> bool {
        match &self.backend {
            Backend::Cpal { .. } => false,
            #[cfg(windows)]
            Backend::Shared(stream) => stream.finished(),
        }
    }

    fn open_cpal(
        device: &cpal::Device,
        queue: &Arc<Mutex<Queue>>,
        mut config: cpal::StreamConfig,
        target_frames: f64,
    ) -> Result<Backend, String> {
        let rate = config.sample_rate as f64;
        let nominal_step = SOURCE_RATE / rate;
        let make_stream = |config: cpal::StreamConfig| {
            let queue = Arc::clone(queue);
            device.build_output_stream(
                config,
                move |data: &mut [f32], info| {
                    if data.is_empty() {
                        return;
                    }
                    let now = Instant::now();
                    let stamp = info.timestamp();
                    let mut queue = queue.lock().unwrap();
                    queue.last_callback = Some(now);
                    queue.period_ms = (data.len() / 2) as f64 * 1000.0 / rate;
                    queue.device_ms =
                        stamp.playback.duration_since(stamp.callback).as_secs_f64() * 1000.0;
                    queue.render(data, nominal_step, target_frames);
                },
                |error| eprintln!("audio: output stream error: {error}"),
                None,
            )
        };
        // The fixed size is only a request; throttling always counts the frames actually
        // received.
        config.buffer_size = cpal::BufferSize::Fixed(128);
        let stream = make_stream(config)
            .or_else(|_| {
                config.buffer_size = cpal::BufferSize::Fixed(256);
                make_stream(config)
            })
            .or_else(|_| {
                config.buffer_size = cpal::BufferSize::Default;
                make_stream(config)
            })
            .map_err(|error| format!("build output stream: {error}"))?;
        stream
            .play()
            .map_err(|error| format!("start output stream: {error}"))?;
        eprintln!("audio: CPAL requested {:?}", config.buffer_size);
        Ok(Backend::Cpal { _stream: stream })
    }

    /// Take one snapshot only; callers wait outside the lock. If the device stalls, wait at
    /// most one frame.
    pub fn wait_time(&self, remainder_ms: f64, limit: Duration) -> Duration {
        let queue = self.queue.lock().unwrap();
        let ms = queue.wait_ms(Instant::now(), self.target_ms, remainder_ms);
        Duration::from_secs_f64(ms / 1000.0).min(limit)
    }

    pub fn stats(&self) -> String {
        let mut queue = self.queue.lock().unwrap();
        let (played, starved, pushed, dropped) =
            (queue.played, queue.starved, queue.pushed, queue.dropped);
        let min = queue.min_fill.take();
        let fill = queue.samples.len() as f64 * 1000.0 / SOURCE_RATE;
        let ahead = std::mem::take(&mut queue.ahead_sum) as f64 * 1000.0
            / SOURCE_RATE
            / std::mem::take(&mut queue.batches).max(1) as f64;
        let (period, device, empty) = (queue.period_ms, queue.device_ms, queue.device_empty);
        drop(queue);
        let min = min.map_or_else(|| "-".into(), |n| n.to_string());
        format!("played {played}, starved {starved}, pushed {pushed}, dropped {dropped}, min {min} frames, queue {fill:.1} ms, mean ahead {ahead:.1} ms, callback {period:.2} ms, device estimate {device:.2} ms, endpoint empty {empty}")
    }

    pub fn push(&mut self, frames: &[[i16; 2]]) {
        if frames.is_empty() {
            return;
        }
        let mut queue = self.queue.lock().unwrap();
        let previous = queue.dropped;
        queue.push(frames);
        let dropped = queue.dropped - previous;
        drop(queue);
        if dropped > 0
            && self
                .last_warning
                .is_none_or(|last| last.elapsed().as_secs() >= 2)
        {
            self.last_warning = Some(Instant::now());
            eprintln!("audio: queue full, dropped {dropped} source frames");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_keeps_the_attack_and_waits_for_a_whole_callback() {
        let mut q = Queue::default();
        let mut data = [1.0; 960];
        let step = SOURCE_RATE / 48_000.0;
        q.push(&[[16384, -16384]; 160]);
        q.render(&mut data, step, 1.0);
        assert_eq!(data, [0.0; 960]);
        assert_eq!(q.samples.len(), 160);
        q.push(&[[0, 0]; 320]);
        q.render(&mut data, step, 1.0);
        assert_eq!(data[..2], [0.5, -0.5]);
        assert_eq!(q.starved, 0);
        assert_eq!(q.played, 960);
    }

    #[test]
    fn a_device_read_does_not_shift_the_frame_deadline() {
        let now = Instant::now();
        let mut q = Queue {
            last_callback: Some(now),
            period_ms: 10.0,
            ..Queue::default()
        };
        q.push(&[[0, 0]; 1760]);
        let mut data = [0.0; 960];
        q.render(&mut data, SOURCE_RATE / 48_000.0, 1.0);
        let next = now + Duration::from_millis(10);
        let before = q.wait_ms(next, MIN_LATENCY_MS, 2.0);
        assert!(before > 0.0);
        q.last_callback = Some(next);
        q.render(&mut data, SOURCE_RATE / 48_000.0, 1.0);
        assert!((q.wait_ms(next, MIN_LATENCY_MS, 2.0) - before).abs() < 1e-6);
        q.push(&[[0, 0]; 160]);
        assert!((q.wait_ms(next, MIN_LATENCY_MS, 2.0) - before - BLOCK_MS).abs() < 1e-6);
    }

    #[test]
    fn queue_cap_cannot_stall_startup_or_disable_pacing() {
        let mut q = Queue {
            last_callback: Some(Instant::now()),
            period_ms: 10.0,
            ..Queue::default()
        };
        q.push(&[[1, 1]; 5]);
        q.push(&vec![[2, 2]; MAX_FRAMES + 1]);
        assert_eq!(q.samples.len(), MAX_FRAMES);
        assert_eq!(q.dropped, 6);
        assert_eq!(q.samples[0], [2, 2]);
        q.render(
            &mut [0.0; 960],
            SOURCE_RATE / 48_000.0,
            queue_target(8, None).1,
        );
        assert!(q.started);
        assert!(q.wait_ms(Instant::now(), MAX_LATENCY_MS, 0.0) > 0.0);
    }

    /// 2, 3 and the rest of the useful range are video frames: the queue target is that
    /// many 60 Hz periods of source audio.
    #[test]
    fn buffer_frames_are_video_frames_for_the_queue_target() {
        for frames in [1u32, 2, 3, 4, 7] {
            let expected_ms = f64::from(frames) * 1000.0 / 60.0;
            let (ms, target) = queue_target(frames, None);
            assert!(
                (ms - expected_ms).abs() < 1e-9,
                "{frames} frames should be {expected_ms} ms, got {ms}"
            );
            let expected_frames = SOURCE_RATE * expected_ms / 1000.0;
            assert!(
                (target - expected_frames).abs() < 1e-9,
                "{frames} frames should target {expected_frames} source frames, got {target}"
            );
        }
    }

    /// Higher buffer settings: 3 frames is 50 ms, 2 frames is about 33 ms.
    #[test]
    fn two_and_three_frames_hit_the_useful_defaults() {
        let (three_ms, three_target) = queue_target(3, None);
        assert!((three_ms - 50.0).abs() < 1e-9);
        assert!((three_target - (SOURCE_RATE * 0.05)).abs() < 1e-6);
        let (two_ms, _) = queue_target(2, None);
        assert!((two_ms - 1000.0 / 30.0).abs() < 1e-9);
    }

    /// Zero frames is a missing setting, not an empty queue: it asks for the shortest
    /// target, one video frame, exactly as one frame does.
    #[test]
    fn zero_buffer_frames_clamps_to_one_video_frame() {
        let (ms, target) = queue_target(0, None);
        assert!((ms - MIN_LATENCY_MS).abs() < 1e-9);
        assert!(
            target >= 1.0,
            "the target must be at least one source frame"
        );
        assert_eq!(queue_target(0, None), queue_target(1, None));
    }

    /// Larger values are capped at the same maximum latency the queue itself is capped at.
    #[test]
    fn buffer_frames_are_capped_at_the_max_latency() {
        for frames in [8u32, 9, 60, u32::MAX] {
            let (ms, target) = queue_target(frames, None);
            assert_eq!(ms, MAX_LATENCY_MS, "{frames} frames should cap at 120 ms");
            let expected = SOURCE_RATE * MAX_LATENCY_MS / 1000.0;
            assert!((target - expected).abs() < 1e-9);
        }
    }

    /// `MIRAI_AUDIO_LATENCY_MS` is an explicit override: it wins over buffer_frames, keeps
    /// its old 0 ..= 120 ms range, and a bad value falls back to the setting.
    #[test]
    fn the_latency_override_wins_and_keeps_its_old_range() {
        assert_eq!(
            queue_target(3, Some(30.0)),
            (30.0, SOURCE_RATE * 30.0 / 1000.0)
        );
        assert_eq!(queue_target(8, Some(45.0)).0, 45.0);
        assert_eq!(queue_target(2, Some(-1.0)), queue_target(2, None));
        assert_eq!(queue_target(2, Some(f64::NAN)), queue_target(2, None));
        assert_eq!(queue_target(2, Some(999.0)).0, MAX_LATENCY_MS);
        let (ms, target) = queue_target(2, Some(0.0));
        assert_eq!(ms, 0.0);
        assert_eq!(target, 1.0);
    }
}
