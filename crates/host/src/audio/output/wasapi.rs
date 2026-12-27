//! Windows shared-mode output. Submit only the next period plus a small scheduling margin to
//! the system rather than filling the whole endpoint buffer. COM objects and device buffers are
//! used only on the audio thread.

use super::{Arc, Instant, Mutex, Queue, SOURCE_RATE};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use windows::core::{w, Owned, Result};
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::Media::Audio::{
    IAudioClient3, IAudioClock, IAudioRenderClient, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, WAVEFORMATEX,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};

pub(super) struct Stream {
    stop: mpsc::Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl Stream {
    pub(super) fn start(
        device: cpal::Device,
        rate: u32,
        queue: Arc<Mutex<Queue>>,
        target: f64,
    ) -> std::result::Result<Self, String> {
        let (stop, stopped) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("mirai-audio".into())
            .spawn(move || {
                if let Err(error) = run(device, rate, &queue, target, ready, stopped) {
                    eprintln!("audio: WASAPI: {error}");
                }
            })
            .map_err(|e| e.to_string())?;
        let stream = Self {
            stop,
            worker: Some(worker),
        };
        let (period, capacity) = started.recv().map_err(|_| "stream did not start")?;
        eprintln!("audio: WASAPI shared, period {period} frames, capacity {capacity} frames");
        Ok(stream)
    }

    pub(super) fn finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Constructed only after COM was initialized successfully on this thread;
        // released last.
        unsafe { CoUninitialize() };
    }
}

fn run(
    device: cpal::Device,
    rate: u32,
    queue: &Mutex<Queue>,
    target: f64,
    ready: mpsc::Sender<(u32, u32)>,
    stopped: mpsc::Receiver<()>,
) -> Result<()> {
    // SAFETY: The device is activated, used and released on this thread. The event handle
    // outlives the client, and the format and written frames are strictly two consecutive f32
    // values, with automatic format conversion disabled.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = Apartment;
        let event = Owned::new(CreateEventW(None, false, false, None)?);
        #[allow(irrefutable_let_patterns)]
        let cpal::platform::DeviceInner::Wasapi(endpoint) = device.as_inner() else {
            return Ok(());
        };
        let Some(endpoint) = endpoint.immdevice() else {
            return Ok(());
        };
        let client: IAudioClient3 = endpoint.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
            nChannels: 2,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let (mut default, mut unit, mut min, mut max) = (0, 0, 0, 0);
        client.GetSharedModeEnginePeriod(&format, &mut default, &mut unit, &mut min, &mut max)?;
        if min == 0 || unit == 0 || min > default {
            return Ok(());
        }
        // Too short a period may make preemption overhead excessive; request at least about
        // 3 ms and align upward.
        let period = (rate * 3).div_ceil(1000).div_ceil(unit) * unit;
        let period = period.clamp(min, default);
        client.InitializeSharedAudioStream(
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            period,
            &format,
            None,
        )?;
        client.SetEventHandle(*event)?;
        let capacity = client.GetBufferSize()?;
        if capacity < period {
            return Ok(());
        }
        let mut depth = (period + period / 4).min(capacity);
        let render: IAudioRenderClient = client.GetService()?;
        let clock: IAudioClock = client.GetService()?;
        let frequency = clock.GetFrequency()? as f64;
        let latency_ms = client.GetStreamLatency()?.max(0) as f64 / 10_000.0;
        let rate = rate as f64;
        let mut written = 0u64;
        let mut submit = || -> Result<()> {
            let padding = client.GetCurrentPadding()?;
            let drained = written != 0 && padding == 0 && depth > period;
            if drained {
                // The endpoint may also be drained by scheduling delay. Leave half a period more
                // next time, up to full.
                depth = (depth + period / 2).min(capacity);
            }
            let count = depth.saturating_sub(padding);
            if count == 0 {
                return Ok(());
            }
            let mut position = 0;
            clock.GetPosition(&mut position, None)?;
            let buffered = (written as f64 / rate - position as f64 / frequency).max(0.0);
            let ptr = render.GetBuffer(count)?;
            // SAFETY: After GetBuffer succeeds, this call owns count negotiated stereo frames;
            // write only before the matching ReleaseBuffer and do not share the slice with other
            // threads.
            let samples = count as usize * 2;
            // The system does not guarantee the returned space is initialized; clear it first,
            // then create the float slice.
            ptr.cast::<f32>().write_bytes(0, samples);
            let data = std::slice::from_raw_parts_mut(ptr.cast::<f32>(), samples);
            {
                let mut q = queue.lock().unwrap();
                q.last_callback = Some(Instant::now());
                q.period_ms = count as f64 * 1000.0 / rate;
                q.device_empty += u64::from(drained);
                q.device_ms = buffered * 1000.0 + latency_ms;
                q.render(data, SOURCE_RATE / rate, target);
            }
            render.ReleaseBuffer(count, 0)?;
            written += u64::from(count);
            Ok(())
        };
        submit()?;
        client.Start()?;
        let priority = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut 0).ok();
        let _ = ready.send((period, capacity));
        let result = loop {
            if stopped.try_recv().is_ok() {
                break Ok(());
            }
            if WaitForSingleObject(*event, 200) != WAIT_OBJECT_0 {
                eprintln!("audio: WASAPI event wait failed or timed out");
                break Ok(());
            }
            if let Err(error) = submit() {
                break Err(error);
            }
        };
        if let Some(priority) = priority {
            let _ = AvRevertMmThreadCharacteristics(priority);
        }
        client.Stop()?;
        result
    }
}
