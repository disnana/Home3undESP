//! One independently clocked WASAPI output. Owned exclusively by the capture/render worker.
use crate::{
    buffering::Buffering,
    platform::{Event, Result},
    render_rate::To44100,
    settings::OutputProfile,
    wasapi::Render,
};
use h3_audio::{limit, ElasticBuffer, Fade, Stereo};
use std::{
    mem::MaybeUninit,
    slice,
    time::{Duration, Instant},
};
use windows::Win32::Media::Audio::*;

pub struct RenderOutput<'a> {
    pub stream: Render,
    writer: IAudioRenderClient,
    pub event: Event,
    pub buffering: Buffering,
    pub fifo: ElasticBuffer<'a>,
    fifo_size: usize,
    capacity: usize,
    converter: Option<To44100>,
    stop_fade: Fade,
    last_event: Instant,
    late_after: Duration,
    pub drain_until: Option<Instant>,
    pub submitted: usize,
    pub silent_skipped: u64,
    pub overflow_dropped: u64,
    pub late: u64,
}

impl<'a> RenderOutput<'a> {
    pub fn open(
        device: &IMMDevice,
        profile: OutputProfile,
        cap_max: usize,
        cap_period: usize,
        storage: &'a mut Vec<Stereo>,
    ) -> Result<Self> {
        let event = Event::new()?;
        let stream = Render::open(device, profile, event.0)?;
        unsafe {
            let writer: IAudioRenderClient = stream.client.GetService()?;
            let capacity = stream.client.GetBufferSize()? as usize;
            if capacity == 0 || capacity > stream.rate {
                return Err("出力端点のバッファ長が範囲外です".into());
            }
            let buffering =
                Buffering::new(profile, stream.rate, stream.period, capacity, cap_period);
            let prime = buffering.render_goal();
            writer.GetBuffer(prime as u32)?;
            writer.ReleaseBuffer(prime as u32, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            let fifo_size = buffering.buffer_size(cap_max);
            storage.resize(fifo_size, [0.; 2]);
            let fifo = ElasticBuffer::new(storage).map_err(|_| "invalid FIFO size")?;
            let late_after =
                Duration::from_secs_f64(1.75 * stream.period as f64 / stream.rate as f64);
            let converter = (stream.rate == 44100).then(To44100::new);
            Ok(Self {
                stream,
                writer,
                event,
                buffering,
                fifo,
                fifo_size,
                capacity,
                converter,
                stop_fade: Fade::new(),
                last_event: Instant::now(),
                late_after,
                drain_until: None,
                submitted: prime,
                silent_skipped: 0,
                overflow_dropped: 0,
                late: 0,
            })
        }
    }

    pub fn start(&mut self) -> Result<()> {
        self.last_event = Instant::now();
        unsafe {
            self.stream.client.Start()?;
        }
        Ok(())
    }

    pub fn reset(&mut self) {
        self.fifo.flush();
        if let Some(c) = &mut self.converter {
            c.reset();
        }
    }

    /// Only a real capacity breach can remove non-silent frames. Reserve one
    /// capture packet as a unit and crossfade the minimum required interval.
    pub fn reserve_packet(&mut self, frames: usize) {
        if self.fifo.fill() + frames > self.fifo_size {
            self.overflow_dropped += self.fifo.shorten_to(self.fifo_size - frames) as u64;
            self.fifo.overruns += 1;
        }
    }

    pub fn host_frames(&self) -> usize {
        self.fifo.fill() + self.buffering.source_frames(self.submitted)
    }
    pub fn fifo_goal(&self, shared_host: Option<usize>) -> usize {
        self.buffering
            .fifo_goal(shared_host)
            .min(self.fifo_size / 2)
    }

    pub fn service(
        &mut self,
        ready: bool,
        captured: bool,
        stopping: bool,
        shared_host: Option<usize>,
        mut process: impl FnMut(Stereo) -> Stereo,
        mut sent: impl FnMut(Stereo),
    ) -> Result<()> {
        if self.drain_until.is_some() {
            return Ok(());
        }
        let now = Instant::now();
        let interval = now - self.last_event;
        if ready {
            self.last_event = now;
        } else if interval > Duration::from_millis(250) {
            return Err("出力端点からの通知が途切れました".into());
        }
        if !ready && !captured && !stopping {
            return Ok(());
        }
        unsafe {
            let padding = self.stream.client.GetCurrentPadding()? as usize;
            let free = self
                .capacity
                .checked_sub(padding)
                .ok_or("端点のパディングが不正です")?;
            let n = self
                .buffering
                .write_frames(padding, self.fifo.fill(), ready, stopping)
                .min(free);
            if n == 0 {
                return Ok(());
            }
            let before = self.fifo.underruns;
            // A drained endpoint despite a full source queue also needs driver
            // headroom. Its wake may have arrived within the late-event threshold.
            let exhausted = ready
                && padding == 0
                && self.submitted > self.stream.period
                && self.fifo.fill() >= self.buffering.target();
            let source_frames = self.buffering.source_frames(n);
            let target = self.fifo_goal(shared_host);
            if let Some(keep) = self.buffering.trim_target(
                self.fifo.fill(),
                source_frames,
                target,
                shared_host.is_some(),
            ) {
                self.silent_skipped += self.fifo.shorten_silence_to(keep) as u64;
            }
            self.fifo.prepare(target, source_frames);
            let data = self.writer.GetBuffer(n as u32)?;
            if data.is_null() || !data.cast::<f32>().is_aligned() {
                self.writer
                    .ReleaseBuffer(n as u32, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                return Err("出力バッファが不正です".into());
            }
            // Every negotiated format is interleaved stereo f32. WASAPI lends
            // exactly n writable frames until ReleaseBuffer on this thread.
            let dst = slice::from_raw_parts_mut(data.cast::<MaybeUninit<Stereo>>(), n);
            let mut gain = 1.;
            let mut next = || {
                gain = self.stop_fade.next(if stopping { 0. } else { 1. });
                let frame = self.fifo.frame_with(&mut process).map(|x| limit(x * gain));
                sent(frame);
                frame
            };
            if let Some(c) = &mut self.converter {
                for v in dst {
                    v.write(c.frame(&mut next).map(limit));
                }
            } else {
                for v in dst {
                    v.write(next());
                }
            }
            self.writer.ReleaseBuffer(n as u32, 0)?;
            self.submitted = padding + n;
            let late = ready && padding == 0 && interval > self.late_after;
            self.late += u64::from(late);
            self.buffering.observe(
                self.fifo.underruns != before,
                late || exhausted,
                source_frames,
            );
            if stopping && gain == 0. {
                self.drain_until = Some(
                    Instant::now()
                        + Duration::from_secs_f64(self.submitted as f64 / self.stream.rate as f64),
                );
            }
        }
        Ok(())
    }
}

impl Drop for RenderOutput<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.stream.client.Stop();
        }
    }
}
