//! Sound output: the emulator pushes 32000 Hz stereo frames into a shared queue; the device callback
//! pulls from it, resampling linearly to the device rate. The device is cpal's (feature `plain-window`) or the `torec_player` library's (SDL3).
//!
//! The emulator is paced by the system clock and the sound card runs on its own, so the two never
//! agree exactly. [`Pipe`] keeps the queue near a target fill by nudging the resampling ratio by a
//! fraction of a percent (inaudible), instead of letting the queue run dry or overflow.
use crate::resample::Resampler;
use crate::AUDIO_RATE;
#[cfg(feature = "plain-window")]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(feature = "plain-window")]
use cpal::{FromSample, SizedSample};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Queue fill the rate control aims for (60 ms): about three emulated frames plus the device period.
pub const TARGET_QUEUED: usize = AUDIO_RATE as usize * 3 / 50;
/// Hard cap of buffered source frames (0.25 s); the oldest audio is dropped beyond this.
const MAX_QUEUED: usize = AUDIO_RATE as usize / 4;
/// Largest relative change of the resampling step the rate control may apply.
const MAX_ADJUST: f64 = 0.005;

/// Counters of audible faults, read by `--stats`.
#[derive(Default)]
pub struct AudioCounters {
    /// Output frames the device asked for while the queue was empty (the last sample was held).
    pub underrun_frames: AtomicU64,
    /// Source frames dropped because the queue passed its cap.
    pub dropped_frames: AtomicU64,
}

/// Queue, resampler and rate control, independent of any sound API (so it can be tested).
pub struct Pipe {
    queue: VecDeque<[i16; 2]>,
    rs: Resampler,
    /// Emulation speed the sound follows: the source is consumed this many times faster (higher pitch), 1 = as it was made.
    speed: f64,
    smooth: f64,
    started: bool,
    counters: Arc<AudioCounters>,
}

/// Step multiplier for the resampler: above 1 when the queue is fuller than the target (consume faster), below 1 when emptier.
pub fn rate_scale(fill: f64) -> f64 {
    rate_scale_for(fill, TARGET_QUEUED as f64)
}

/// [`rate_scale`] around another target fill (the sound of a fast-forward holds `speed` times as many source frames for the same time).
pub fn rate_scale_for(fill: f64, target: f64) -> f64 {
    1.0 + ((fill - target) / target).clamp(-1.0, 1.0) * MAX_ADJUST
}

impl Pipe {
    pub fn new(device_rate: u32, counters: Arc<AudioCounters>) -> Pipe {
        Pipe {
            queue: VecDeque::with_capacity(MAX_QUEUED),
            rs: Resampler::new(AUDIO_RATE, device_rate),
            speed: 1.0,
            smooth: TARGET_QUEUED as f64,
            started: false,
            counters,
        }
    }

    /// Queue interleaved stereo i16 at the source rate.
    pub fn push(&mut self, samples: &[i16]) {
        for c in samples.as_chunks::<2>().0 {
            self.queue.push_back([c[0], c[1]]);
        }
        let over = self.queue.len().saturating_sub(MAX_QUEUED);
        if over > 0 {
            self.queue.drain(..over);
            self.counters
                .dropped_frames
                .fetch_add(over as u64, Ordering::Relaxed);
        }
    }

    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Drop everything queued (fast-forward starts or ends, the game is paused) and prebuffer again: silence until then.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.started = false;
    }

    /// Play the queue `speed` times faster (the emulator now produces `speed` times as many samples per second).
    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
    }

    /// Fill `out` with device-rate frames. Silence until the target has been queued once (no underrun at start-up).
    pub fn render(&mut self, out: &mut [[i16; 2]]) {
        let target = TARGET_QUEUED as f64 * self.speed;
        if !self.started {
            if (self.queue.len() as f64) < target {
                out.fill([0, 0]);
                return;
            }
            self.started = true;
        }
        self.smooth += (self.queue.len() as f64 - self.smooth) * 0.05;
        self.rs
            .set_scale(rate_scale_for(self.smooth, target) * self.speed);
        let mut under = 0u64;
        for o in out.iter_mut() {
            let q = &mut self.queue;
            let mut missed = false;
            *o = self.rs.next_frame(|| {
                let s = q.pop_front();
                missed |= s.is_none();
                s
            });
            under += missed as u64;
        }
        if under > 0 {
            self.counters
                .underrun_frames
                .fetch_add(under, Ordering::Relaxed);
        }
    }
}

/// What a sound callback needs: the queue, the volume and a scratch buffer.
pub struct AudioShared {
    pipe: Arc<Mutex<Pipe>>,
    gain: Arc<AtomicU32>,
    scratch: Mutex<Vec<[i16; 2]>>,
}

impl AudioShared {
    /// Fills interleaved stereo `out` with device-rate frames.
    pub fn render(&self, out: &mut [f32]) {
        let mut tmp = self.scratch.lock().unwrap();
        tmp.resize(out.len() / 2, [0, 0]);
        self.pipe.lock().unwrap().render(&mut tmp);
        let g = f32::from_bits(self.gain.load(Ordering::Relaxed));
        for (o, s) in out.as_chunks_mut::<2>().0.iter_mut().zip(tmp.iter()) {
            o[0] = s[0] as f32 / 32768.0 * g;
            o[1] = s[1] as f32 / 32768.0 * g;
        }
    }
}

pub struct AudioOut {
    /// The device stream of the plain window (cpal); the library's stream lives in the library.
    _stream: Option<Box<dyn std::any::Any>>,
    pipe: Arc<Mutex<Pipe>>,
    counters: Arc<AudioCounters>,
    gain: Arc<AtomicU32>,
}

impl AudioOut {
    /// A queue for a device of `rate` Hz that something else plays.
    pub fn with_rate(rate: u32) -> AudioOut {
        let counters = Arc::new(AudioCounters::default());
        AudioOut {
            _stream: None,
            pipe: Arc::new(Mutex::new(Pipe::new(rate, counters.clone()))),
            counters,
            gain: Arc::new(AtomicU32::new(1.0f32.to_bits())),
        }
    }

    pub fn shared(&self) -> AudioShared {
        AudioShared {
            pipe: self.pipe.clone(),
            gain: self.gain.clone(),
            scratch: Mutex::new(Vec::new()),
        }
    }

    /// The volume setting, 0..1 (perceived loudness: the gain is its square); 1 leaves the samples as they are.
    pub fn set_volume(&self, volume: f32) {
        let v = volume.clamp(0.0, 1.0);
        self.gain.store((v * v).to_bits(), Ordering::Relaxed);
    }

    /// Queue interleaved stereo i16 at the source rate.
    pub fn push(&self, samples: &[i16]) {
        self.pipe.lock().unwrap().push(samples);
    }

    /// Source frames currently buffered.
    pub fn queued(&self) -> usize {
        self.pipe.lock().unwrap().queued()
    }

    /// Drop everything queued (fast-forward starts or ends, the game is paused) and prebuffer again.
    pub fn clear(&self) {
        self.pipe.lock().unwrap().clear();
    }

    /// Play at `speed` times the pitch and tempo (see [`Pipe::set_speed`]).
    pub fn set_speed(&self, speed: f64) {
        self.pipe.lock().unwrap().set_speed(speed);
    }

    pub fn counters(&self) -> &AudioCounters {
        &self.counters
    }
}

#[cfg(feature = "plain-window")]
impl AudioOut {
    /// None (with a message on stderr) if there is no usable output device.
    pub fn new() -> Option<AudioOut> {
        match Self::try_new() {
            Ok(a) => Some(a),
            Err(e) => {
                eprintln!("audio disabled: {e}");
                None
            }
        }
    }

    fn try_new() -> Result<AudioOut, String> {
        let host = cpal::default_host();
        let dev = host.default_output_device().ok_or("no output device")?;
        let cfg = dev.default_output_config().map_err(|e| e.to_string())?;
        let rate = cfg.sample_rate().0;
        let ch = cfg.channels() as usize;
        let mut out = AudioOut::with_rate(rate);
        let shared = Arc::new(out.shared());
        let sc: cpal::StreamConfig = cfg.clone().into();
        let stream = match cfg.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&dev, &sc, shared, ch),
            cpal::SampleFormat::I16 => build::<i16>(&dev, &sc, shared, ch),
            cpal::SampleFormat::U16 => build::<u16>(&dev, &sc, shared, ch),
            cpal::SampleFormat::I32 => build::<i32>(&dev, &sc, shared, ch),
            f => return Err(format!("unsupported sample format {f:?}")),
        }?;
        stream.play().map_err(|e| e.to_string())?;
        eprintln!(
            "audio: {} @ {rate} Hz, {ch} ch, {:?}",
            dev.name().unwrap_or_else(|_| "unnamed device".into()),
            cfg.sample_format()
        );
        out._stream = Some(Box::new(stream));
        Ok(out)
    }
}

#[cfg(feature = "plain-window")]
fn build<T: SizedSample + FromSample<f32>>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    shared: Arc<AudioShared>,
    ch: usize,
) -> Result<cpal::Stream, String> {
    let mut tmp: Vec<f32> = Vec::new();
    dev.build_output_stream(
        cfg,
        move |data: &mut [T], _| {
            tmp.resize(data.len() / ch * 2, 0.0);
            shared.render(&mut tmp);
            for (frame, s) in data.chunks_mut(ch).zip(tmp.as_chunks::<2>().0) {
                let (l, r) = (s[0], s[1]);
                for (i, o) in frame.iter_mut().enumerate() {
                    let v = match (ch, i) {
                        (1, _) => (l + r) * 0.5,
                        (_, 0) => l,
                        (_, 1) => r,
                        _ => 0.0,
                    };
                    *o = T::from_sample(v);
                }
            }
        },
        |e| eprintln!("audio stream error: {e}"),
        None,
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fast-forward at 2x with the sound following (`set_speed`): twice the samples arrive per second and are played twice as
    /// fast, so the queue neither runs dry nor overflows.
    #[test]
    fn sound_at_double_speed_neither_underruns_nor_drops() {
        let counters = Arc::new(AudioCounters::default());
        let dev_rate = 48_000u32;
        let mut pipe = Pipe::new(dev_rate, counters.clone());
        pipe.set_speed(2.0);
        let frame_src = AUDIO_RATE as f64 / 60.0;
        let (mut t_emu, mut src_owed, mut dev_owed) = (0.0f64, 0.0f64, 0.0f64);
        let mut out = vec![[0i16; 2]; 64];
        for ms in 0..20_000u32 {
            let t = ms as f64 / 1000.0;
            while t_emu <= t {
                src_owed += frame_src;
                let n = src_owed.floor() as usize;
                src_owed -= n as f64;
                pipe.push(&vec![100i16; n * 2]);
                t_emu += 1.0 / 120.0;
            }
            dev_owed += dev_rate as f64 / 1000.0;
            while dev_owed >= 1.0 {
                let n = (dev_owed as usize).min(out.len());
                pipe.render(&mut out[..n]);
                dev_owed -= n as f64;
            }
        }
        assert_eq!(counters.dropped_frames.load(Ordering::Relaxed), 0);
        // Start-up prebuffering aside, the queue never ran dry.
        assert!(
            counters.underrun_frames.load(Ordering::Relaxed) < 200,
            "underruns {}",
            counters.underrun_frames.load(Ordering::Relaxed)
        );
    }

    /// A device clock that is `ppm` parts per million fast or slow against the emulator's clock must neither
    /// underrun nor drop audio over a minute, and the queue must settle near the target.
    fn drift(ppm: f64) -> (u64, u64, usize) {
        let counters = Arc::new(AudioCounters::default());
        let dev_rate = 48_000u32;
        let mut pipe = Pipe::new(dev_rate, counters.clone());
        let frame_src = AUDIO_RATE as f64 / 60.0988;
        let dev_per_s = dev_rate as f64 * (1.0 + ppm * 1e-6);
        // 1 ms steps: one emulator frame every 1/60.0988 s, the device renders what a 1 ms slice needs
        let (mut t_emu, mut src_owed, mut dev_owed) = (0.0f64, 0.0f64, 0.0f64);
        let mut out = vec![[0i16; 2]; 64];
        for ms in 0..60_000u32 {
            let t = ms as f64 / 1000.0;
            while t_emu <= t {
                src_owed += frame_src;
                let n = src_owed.floor() as usize;
                src_owed -= n as f64;
                pipe.push(&vec![100i16; n * 2]);
                t_emu += 1.0 / 60.0988;
            }
            dev_owed += dev_per_s / 1000.0;
            while dev_owed >= 1.0 {
                let n = (dev_owed as usize).min(out.len());
                pipe.render(&mut out[..n]);
                dev_owed -= n as f64;
            }
        }
        (
            counters.underrun_frames.load(Ordering::Relaxed),
            counters.dropped_frames.load(Ordering::Relaxed),
            pipe.queued(),
        )
    }

    #[test]
    fn rate_control_absorbs_clock_drift() {
        for ppm in [-3000.0, -500.0, 0.0, 500.0, 3000.0] {
            let (under, dropped, fill) = drift(ppm);
            assert_eq!((under, dropped), (0, 0), "{ppm} ppm");
            assert!(
                fill > TARGET_QUEUED / 5 && fill < TARGET_QUEUED * 2,
                "{ppm} ppm: fill {fill}"
            );
        }
    }

    #[test]
    fn scale_is_bounded_and_monotonic() {
        assert!((rate_scale(TARGET_QUEUED as f64) - 1.0).abs() < 1e-12);
        assert!(rate_scale(0.0) >= 1.0 - MAX_ADJUST - 1e-12);
        assert!(rate_scale(1e9) <= 1.0 + MAX_ADJUST + 1e-12);
        assert!(
            rate_scale(0.0) < rate_scale(TARGET_QUEUED as f64)
                && rate_scale(TARGET_QUEUED as f64) < rate_scale(2.0 * TARGET_QUEUED as f64)
        );
    }

    #[test]
    fn silent_until_prebuffered() {
        let mut p = Pipe::new(48_000, Arc::new(AudioCounters::default()));
        let mut out = [[1i16; 2]; 8];
        p.render(&mut out);
        assert!(out.iter().all(|f| *f == [0, 0]));
        assert_eq!(p.counters.underrun_frames.load(Ordering::Relaxed), 0);
    }
}
