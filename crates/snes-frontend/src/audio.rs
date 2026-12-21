//! cpal output: emulator pushes 32000 Hz stereo frames into a shared queue; the device callback
//! pulls from it, resampling linearly to the device rate.
use crate::resample::Resampler;
use crate::AUDIO_RATE;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Max buffered source frames (~0.25 s); older audio is dropped beyond this.
const MAX_QUEUED: usize = AUDIO_RATE as usize / 4;

type Queue = Arc<Mutex<VecDeque<[i16; 2]>>>;

pub struct AudioOut {
    _stream: cpal::Stream,
    queue: Queue,
}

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
        let queue: Queue = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_QUEUED)));
        let rate = cfg.sample_rate().0;
        let ch = cfg.channels() as usize;
        let sc: cpal::StreamConfig = cfg.clone().into();
        let stream = match cfg.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&dev, &sc, queue.clone(), rate, ch),
            cpal::SampleFormat::I16 => build::<i16>(&dev, &sc, queue.clone(), rate, ch),
            cpal::SampleFormat::U16 => build::<u16>(&dev, &sc, queue.clone(), rate, ch),
            cpal::SampleFormat::I32 => build::<i32>(&dev, &sc, queue.clone(), rate, ch),
            f => return Err(format!("unsupported sample format {f:?}")),
        }?;
        stream.play().map_err(|e| e.to_string())?;
        eprintln!(
            "audio: {} @ {rate} Hz, {ch} ch, {:?}",
            dev.name().unwrap_or_else(|_| "unnamed device".into()),
            cfg.sample_format()
        );
        Ok(AudioOut { _stream: stream, queue })
    }

    /// Queue interleaved stereo i16 at 32000 Hz.
    pub fn push(&self, samples: &[i16]) {
        let mut q = self.queue.lock().unwrap();
        for c in samples.chunks_exact(2) {
            q.push_back([c[0], c[1]]);
        }
        let over = q.len().saturating_sub(MAX_QUEUED);
        if over > 0 {
            q.drain(..over);
        }
    }

    /// Source frames currently buffered.
    pub fn queued(&self) -> usize {
        self.queue.lock().unwrap().len()
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    queue: Queue,
    rate: u32,
    ch: usize,
) -> Result<cpal::Stream, String> {
    let mut rs = Resampler::new(AUDIO_RATE, rate);
    dev.build_output_stream(
        cfg,
        move |data: &mut [T], _| {
            let mut q = queue.lock().unwrap();
            for frame in data.chunks_mut(ch) {
                let s = rs.next_frame(|| q.pop_front());
                let (l, r) = (s[0] as f32 / 32768.0, s[1] as f32 / 32768.0);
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
