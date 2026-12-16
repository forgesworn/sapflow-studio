//! Native input is opened only after an explicit soundcheck. The callback
//! does no file I/O, allocation, logging or locking.
use crate::{Format, Source};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, Sample, SampleFormat, SizedSample};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

pub fn devices() -> Vec<Source> {
    let host = cpal::default_host();
    let default = host.default_input_device().and_then(|d| d.id().ok());
    let mut result = Vec::new();
    if let Ok(devices) = host.input_devices() {
        for device in devices {
            if let (Ok(id), Ok(info)) = (device.id(), device.description()) {
                let name = info.name().to_string();
                let first = Some(&id) == default.as_ref();
                let source = Source::Device { id, name };
                if first {
                    result.insert(0, source)
                } else {
                    result.push(source)
                }
            }
        }
    }
    result
}

struct Feed {
    channels: usize,
    tx: Producer<[f32; 2]>,
    failed: Arc<AtomicBool>,
}

impl Feed {
    fn push<T: Sample>(&mut self, input: &[T])
    where
        f32: FromSample<T>,
    {
        if self.failed.load(Ordering::Relaxed) {
            return;
        }
        if !input.len().is_multiple_of(self.channels)
            || self.tx.slots() < input.len() / self.channels
        {
            self.failed.store(true, Ordering::Release);
            return;
        }
        for frame in input.chunks_exact(self.channels) {
            let left = frame[0].to_sample::<f32>();
            let right = frame.get(1).map_or(left, |r| r.to_sample::<f32>());
            if !left.is_finite() || !right.is_finite() || self.tx.push([left, right]).is_err() {
                self.failed.store(true, Ordering::Release);
                break;
            }
        }
    }
    fn stream<T: SizedSample>(
        mut self,
        device: &Device,
        config: cpal::StreamConfig,
    ) -> Result<cpal::Stream, cpal::Error>
    where
        f32: FromSample<T>,
    {
        let failed = self.failed.clone();
        device.build_input_stream(
            config,
            move |data: &[T], _| self.push(data),
            move |_| failed.store(true, Ordering::Release),
            None,
        )
    }
}

enum Driver {
    Device {
        stream: cpal::Stream,
        rx: Consumer<[f32; 2]>,
        failed: Arc<AtomicBool>,
    },
    Tone {
        start: Instant,
        generated: u64,
    },
}

pub struct Input {
    pub format: Format,
    driver: Driver,
}

impl Input {
    pub fn open(source: Source) -> Result<Self, &'static str> {
        let Source::Device { id, .. } = source else {
            return Ok(Self {
                format: Format {
                    rate: 48000,
                    channels: 2,
                },
                driver: Driver::Tone {
                    start: Instant::now(),
                    generated: 0,
                },
            });
        };
        let device = cpal::default_host()
            .device_by_id(&id)
            .ok_or("The chosen input is no longer available.")?;
        let config = device
            .default_input_config()
            .map_err(|_| "Cannot read this input. Check device settings and microphone access.")?;
        let format = Format {
            rate: config.sample_rate(),
            channels: config.channels().min(2),
        };
        if !format.valid() {
            return Err("Select an input between 8 and 192 kHz.");
        }
        let (tx, rx) = RingBuffer::new(format.rate as usize * 2);
        let failed = Arc::new(AtomicBool::new(false));
        let feed = Feed {
            channels: usize::from(config.channels()),
            tx,
            failed: failed.clone(),
        };
        let stream = match config.sample_format() {
            SampleFormat::F32 => feed.stream::<f32>(&device, config.into()),
            SampleFormat::F64 => feed.stream::<f64>(&device, config.into()),
            SampleFormat::I16 => feed.stream::<i16>(&device, config.into()),
            SampleFormat::I24 => feed.stream::<cpal::I24>(&device, config.into()),
            SampleFormat::I32 => feed.stream::<i32>(&device, config.into()),
            SampleFormat::U16 => feed.stream::<u16>(&device, config.into()),
            SampleFormat::U8 => feed.stream::<u8>(&device, config.into()),
            _ => return Err("Unsupported input format. Select a different device."),
        }
        .map_err(|_| "Cannot open this input. Check microphone access and other audio apps.")?;
        stream.play().map_err(|_| "Cannot start the audio input.")?;
        Ok(Self {
            format,
            driver: Driver::Device { stream, rx, failed },
        })
    }

    pub fn read(&mut self, samples: &mut Vec<f32>) -> Result<(), &'static str> {
        samples.clear();
        match &mut self.driver {
            Driver::Device { rx, failed, stream } => {
                let _keep_alive = stream;
                if failed.load(Ordering::Acquire) || rx.is_abandoned() {
                    return Err("Audio interrupted. Check the input and disk speed.");
                }
                for _ in 0..rx.slots() {
                    let [l, r] = rx.pop().expect("single consumer");
                    samples.push(l);
                    if self.format.channels == 2 {
                        samples.push(r);
                    }
                }
            }
            Driver::Tone { start, generated } => {
                let end = (start.elapsed().as_micros() * 48 / 1000) as u64;
                if end.saturating_sub(*generated) > 96000 {
                    return Err("The test input stalled.");
                }
                for n in *generated..end {
                    let phase = (n % 48000) as f32 * std::f32::consts::TAU / 48000.;
                    samples.push((phase * 440.).sin() * 0.25);
                    samples.push((phase * 880.).sin() * 0.125);
                }
                *generated = end;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_preserves_first_pair_and_reports_overrun_without_partial_frames() {
        let (tx, mut rx) = RingBuffer::new(2);
        let failed = Arc::new(AtomicBool::new(false));
        let mut feed = Feed {
            channels: 3,
            tx,
            failed: failed.clone(),
        };
        feed.push(&[-16384i16, 8192, 3000]);
        assert!(!failed.load(Ordering::Acquire));
        feed.push(&[1i16; 6]);
        assert!(failed.load(Ordering::Acquire));
        assert_eq!(rx.slots(), 1);
        assert_eq!(rx.pop().unwrap(), [-0.5, 0.25]);
    }
}
