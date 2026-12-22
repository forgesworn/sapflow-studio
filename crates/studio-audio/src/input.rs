//! Native input is opened only after an explicit soundcheck. The callback
//! does no file I/O, allocation, logging or locking.
use crate::routing::{AtomicRoute, ChannelRoute};
use crate::{Format, Source, Tracks, tracks::Extra};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, Sample, SampleFormat, SizedSample};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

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

#[derive(Clone, Copy, Debug, PartialEq)]
struct CapturedFrame {
    samples: [f32; 2],
    extra: Extra,
    generation: u32,
    callback_frames: u32,
    remaining: u32,
    received: Instant,
}

/// Conservative capture clock for one desk read. Project each callback
/// back to the start of this batch and keep the earliest estimate. Neither
/// coalescing nor splitting a callback may make queued audio younger.
#[derive(Default)]
pub(super) struct Timing {
    pub largest_callback: usize,
    pub started: Option<Instant>,
}

impl Timing {
    fn observe(&mut self, frame: &CapturedFrame, offset: usize, rate: u32) {
        self.largest_callback = self.largest_callback.max(frame.callback_frames as usize);
        if offset == 0 || frame.remaining == frame.callback_frames {
            let span = Duration::from_secs_f64(
                (offset + frame.remaining as usize) as f64 / f64::from(rate),
            );
            let start = frame.received.checked_sub(span).unwrap_or(frame.received);
            self.started = Some(self.started.map_or(start, |prior| prior.min(start)));
        }
    }
}

struct Feed {
    channels: usize,
    route: Arc<AtomicRoute>,
    tx: Producer<CapturedFrame>,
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
        if self.channels == 0
            || !input.len().is_multiple_of(self.channels)
            || self.tx.slots() < input.len() / self.channels
        {
            self.failed.store(true, Ordering::Release);
            return;
        }
        // The bounded two-second ring has at most 384,000 frames.
        let callback_frames = (input.len() / self.channels) as u32;
        let active = self.route.load();
        let extra = self.route.extras();
        let multitrack = extra.iter().any(|&ch| ch != 0);
        let left_idx = usize::from(active.left_idx);
        let right_idx = usize::from(active.right_idx);
        let stereo = active.out_channels == 2;
        if left_idx >= self.channels
            || (stereo && right_idx >= self.channels)
            || extra.iter().any(|&ch| usize::from(ch) > self.channels)
        {
            self.failed.store(true, Ordering::Release);
            return;
        }
        let received = Instant::now();
        for (index, frame) in input.chunks_exact(self.channels).enumerate() {
            let left = frame[left_idx].to_sample::<f32>();
            let right = if stereo {
                frame[right_idx].to_sample::<f32>()
            } else {
                0.0
            };
            let mut raw = Extra::default();
            if multitrack {
                for (out, &channel) in raw.iter_mut().zip(&extra) {
                    if channel != 0 {
                        *out = frame[usize::from(channel - 1)].to_sample::<f32>();
                    }
                }
            }
            if !left.is_finite()
                || !right.is_finite()
                || self
                    .tx
                    .push(CapturedFrame {
                        samples: [left, right],
                        extra: raw,
                        generation: active.generation,
                        callback_frames,
                        remaining: callback_frames - index as u32,
                        received,
                    })
                    .is_err()
            {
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

pub(crate) struct ManagedStream(Option<cpal::Stream>);

impl ManagedStream {
    pub(crate) fn new(stream: cpal::Stream) -> Self {
        Self(Some(stream))
    }

    fn take(&mut self) -> Option<cpal::Stream> {
        self.0.take()
    }
}

impl Drop for ManagedStream {
    fn drop(&mut self) {
        if let Some(stream) = self.0.take() {
            retire_stream(stream, Duration::ZERO);
        }
    }
}

struct RetirePermit(&'static std::sync::atomic::AtomicUsize);

impl Drop for RetirePermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

static RETIRE_WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn retire_with<F: FnOnce() + Send + 'static>(work: F, wait: Duration) {
    let permit = RETIRE_WORKERS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        (n < 16).then_some(n + 1)
    });
    if permit.is_err() {
        if wait > Duration::ZERO {
            work();
        }
        return;
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
    let spawned = std::thread::Builder::new()
        .name("Studio audio close".into())
        .spawn(move || {
            let _permit = RetirePermit(&RETIRE_WORKERS);
            work();
            let _ = tx.send(());
        });
    match spawned {
        Ok(_) => {
            if wait > Duration::ZERO {
                let _ = rx.recv_timeout(wait);
            }
        }
        Err(_) => {
            RETIRE_WORKERS.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

pub(crate) fn retire_stream(stream: cpal::Stream, wait: Duration) {
    retire_with(move || drop(stream), wait);
}

fn select_input_config(device: &Device) -> Result<cpal::SupportedStreamConfig, &'static str> {
    if let Ok(cfg) = device.default_input_config()
        && (8000..=192000).contains(&cfg.sample_rate())
        && (1..=64).contains(&cfg.channels())
    {
        return Ok(cfg);
    }
    #[cfg(target_os = "linux")]
    if let Ok(ranges) = device.supported_input_configs() {
        let mut best: Option<(u8, cpal::SupportedStreamConfig)> = None;
        for range in ranges {
            if !(1..=64).contains(&range.channels()) {
                continue;
            }
            let fmt_rank = match range.sample_format() {
                SampleFormat::F32 => 0,
                SampleFormat::I32 => 1,
                SampleFormat::I24 => 2,
                SampleFormat::I16 => 3,
                SampleFormat::F64 => 4,
                SampleFormat::U16 | SampleFormat::U8 => 5,
                _ => continue,
            };
            let picked = [48_000u32, 44_100]
                .into_iter()
                .find_map(|rate| range.try_with_sample_rate(rate))
                .or_else(|| {
                    let max_r = range
                        .max_sample_rate()
                        .min(192_000)
                        .max(range.min_sample_rate());
                    range.try_with_sample_rate(max_r)
                });
            let Some(cfg) = picked else { continue };
            if !(8000..=192000).contains(&cfg.sample_rate()) {
                continue;
            }
            let rate_rank = match cfg.sample_rate() {
                48_000 => 0u8,
                44_100 => 1,
                _ => 2,
            };
            let ch_rank = u8::from(cfg.channels() < 2);
            let score = rate_rank * 20 + ch_rank * 8 + fmt_rank;
            if best
                .as_ref()
                .is_none_or(|(best_score, _)| score < *best_score)
            {
                best = Some((score, cfg));
            }
        }
        if let Some((_, cfg)) = best {
            return Ok(cfg);
        }
    }
    Err("Cannot read this input. Check device settings and microphone access.")
}

enum Driver {
    Device {
        stream: ManagedStream,
        rx: Consumer<CapturedFrame>,
        failed: Arc<AtomicBool>,
        route: Arc<AtomicRoute>,
        generation: u32,
    },
    Tone {
        start: Instant,
        generated: u64,
    },
    #[cfg(test)]
    Synthetic {
        rx: Consumer<CapturedFrame>,
        failed: Arc<AtomicBool>,
        route: Arc<AtomicRoute>,
        generation: u32,
    },
}

pub struct Input {
    pub format: Format,
    input_channels: u16,
    route: ChannelRoute,
    tracks: Tracks,
    pub(crate) extra: Vec<Extra>,
    pub(super) timing: Timing,
    driver: Driver,
    #[cfg(test)]
    pub(super) after_read: Option<crate::opening::Gate>,
}

/// Each batch is one bounded ring snapshot. A second snapshot is only
/// possible at shutdown if a fault raced consumption of the first.
pub(super) struct Tail {
    pub samples: Vec<f32>,
    pub extra: Vec<Extra>,
}

impl Input {
    pub fn open(source: Source) -> Result<Self, &'static str> {
        Self::open_with_route(source, None)
    }

    pub fn open_with_route(
        source: Source,
        requested: Option<ChannelRoute>,
    ) -> Result<Self, &'static str> {
        let Source::Device { id, .. } = source else {
            let input_channels = 2;
            let route = match requested {
                Some(r) => r.validate(input_channels)?,
                None => ChannelRoute::default_for(input_channels)?,
            };
            return Ok(Self {
                format: Format {
                    rate: 48000,
                    channels: route.output_channels(),
                },
                input_channels,
                route,
                tracks: Tracks::default(),
                extra: Vec::new(),
                timing: Timing::default(),
                driver: Driver::Tone {
                    start: Instant::now(),
                    generated: 0,
                },
                #[cfg(test)]
                after_read: None,
            });
        };
        let device = cpal::default_host()
            .device_by_id(&id)
            .ok_or("The chosen input is no longer available.")?;
        let config = select_input_config(&device)?;
        let input_channels = config.channels();
        let route = match requested {
            Some(r) => r.validate(input_channels)?,
            None => ChannelRoute::default_for(input_channels)?,
        };
        let format = Format {
            rate: config.sample_rate(),
            channels: route.output_channels(),
        };
        if !format.valid() {
            return Err("Select an input between 8 and 192 kHz.");
        }
        let (tx, rx) = RingBuffer::new(format.rate as usize * 2);
        let failed = Arc::new(AtomicBool::new(false));
        let atomic_route = Arc::new(AtomicRoute::new(route));
        let generation = atomic_route.load().generation;
        let feed = Feed {
            channels: usize::from(input_channels),
            route: atomic_route.clone(),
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
            input_channels,
            route,
            tracks: Tracks::default(),
            extra: Vec::new(),
            timing: Timing::default(),
            driver: Driver::Device {
                stream: ManagedStream::new(stream),
                rx,
                failed,
                route: atomic_route,
                generation,
            },
            #[cfg(test)]
            after_read: None,
        })
    }

    pub fn input_channels(&self) -> u16 {
        self.input_channels
    }

    pub fn route(&self) -> ChannelRoute {
        self.route
    }

    pub(crate) fn supports_tracks(&self) -> bool {
        !matches!(self.driver, Driver::Tone { .. })
    }

    pub(crate) fn set_tracks(&mut self, tracks: Tracks) -> Result<(), &'static str> {
        tracks.validate(self.route, self.input_channels)?;
        match &mut self.driver {
            Driver::Device {
                route, generation, ..
            } => {
                *generation = route.select(self.route, tracks);
            }
            #[cfg(test)]
            Driver::Synthetic {
                route, generation, ..
            } => {
                *generation = route.select(self.route, tracks);
            }
            Driver::Tone { .. } => return Err("Choose a mixer for extra channels."),
        }
        self.extra.clear();
        self.tracks = tracks;
        Ok(())
    }

    /// Update the active channel routing atomically without reopening or switching devices.
    /// Returns Ok(true) when the route changed, Ok(false) when already active.
    pub fn set_route(&mut self, route: ChannelRoute) -> Result<bool, &'static str> {
        let route = route.validate(self.input_channels)?;
        if route == self.route {
            return Ok(false);
        }
        self.route = route;
        self.tracks = Tracks::default();
        self.extra.clear();
        self.format.channels = route.output_channels();
        match &mut self.driver {
            Driver::Device {
                route: atomic,
                generation,
                ..
            } => {
                *generation = atomic.update(route);
            }
            Driver::Tone { .. } => {}
            #[cfg(test)]
            Driver::Synthetic {
                route: atomic,
                generation,
                ..
            } => {
                *generation = atomic.update(route);
            }
        }
        Ok(true)
    }

    pub fn read(&mut self, samples: &mut Vec<f32>) -> Result<(), &'static str> {
        samples.clear();
        self.extra.clear();
        self.timing = Timing::default();
        let extra = self.tracks.active().then_some(&mut self.extra);
        match &mut self.driver {
            Driver::Device {
                rx,
                failed,
                stream,
                generation,
                ..
            } => {
                let _keep_alive = stream;
                read_ring(
                    rx,
                    failed,
                    *generation,
                    self.format,
                    samples,
                    extra,
                    &mut self.timing,
                )
            }
            Driver::Tone { start, generated } => {
                let end = (start.elapsed().as_micros() * 48 / 1000) as u64;
                if end.saturating_sub(*generated) > 96000 {
                    return Err("The test input stalled.");
                }
                for n in *generated..end {
                    let phase = (n % 48000) as f32 * std::f32::consts::TAU / 48000.;
                    let raw = [(phase * 440.).sin() * 0.25, (phase * 880.).sin() * 0.125];
                    match self.route {
                        ChannelRoute::Mono(ch) => {
                            samples.push(raw[usize::from(ch - 1)]);
                        }
                        ChannelRoute::Pair { left, right } => {
                            samples.push(raw[usize::from(left - 1)]);
                            samples.push(raw[usize::from(right - 1)]);
                        }
                    }
                }
                *generated = end;
                Ok(())
            }
            #[cfg(test)]
            Driver::Synthetic {
                rx,
                failed,
                generation,
                ..
            } => read_ring(
                rx,
                failed,
                *generation,
                self.format,
                samples,
                extra,
                &mut self.timing,
            ),
        }
    }

    /// The independent recorder can save complete frames which arrived before
    /// a disconnect. A failed read may therefore carry a final valid prefix.
    /// The caller must mute monitoring and mark both copies interrupted. A
    /// preview or live publisher still uses the strict read above.
    pub(crate) fn read_recorder(&mut self, samples: &mut Vec<f32>) -> Result<(), &'static str> {
        let result = self.read(samples);
        #[cfg(test)]
        if !samples.is_empty()
            && let Some(gate) = self.after_read.take()
        {
            gate.wait()?;
        }
        let (rx, failed, generation) = match &mut self.driver {
            Driver::Device {
                rx,
                failed,
                generation,
                ..
            } => (rx, failed, *generation),
            #[cfg(test)]
            Driver::Synthetic {
                rx,
                failed,
                generation,
                ..
            } => (rx, failed, *generation),
            Driver::Tone { .. } => return result,
        };
        // If read() saw a fault it did not consume anything. A fault racing
        // a successful read must not append a second ring to that batch.
        if result.is_err() {
            drain_ring(
                rx,
                generation,
                self.format,
                samples,
                self.tracks.active().then_some(&mut self.extra),
                &mut self.timing,
            );
        } else if failed.load(Ordering::Acquire) || rx.is_abandoned() {
            return Err(INTERRUPTED);
        }
        result
    }

    pub(super) fn interrupted_tail(self, samples: Vec<f32>) -> Vec<Tail> {
        let mut tail = Vec::with_capacity(2);
        if !samples.is_empty() {
            tail.push(Tail {
                samples,
                extra: self.extra,
            });
        }
        let (mut rx, generation) = match self.driver {
            Driver::Device {
                mut stream,
                rx,
                generation,
                ..
            } => {
                // Stop the callback with a bounded teardown wait so a wedged
                // ALSA or PipeWire driver cannot block WAV tail recovery.
                if let Some(s) = stream.take() {
                    retire_stream(s, Duration::from_millis(250));
                }
                (rx, generation)
            }
            #[cfg(test)]
            Driver::Synthetic { rx, generation, .. } => (rx, generation),
            Driver::Tone { .. } => return tail,
        };
        let mut last = Tail {
            samples: vec![],
            extra: vec![],
        };
        drain_ring(
            &mut rx,
            generation,
            self.format,
            &mut last.samples,
            self.tracks.active().then_some(&mut last.extra),
            &mut Timing::default(),
        );
        if !last.samples.is_empty() {
            tail.push(last);
        }
        tail
    }

    #[cfg(test)]
    pub(crate) fn synthetic(
        rate: u32,
        input_channels: u16,
        requested: Option<ChannelRoute>,
    ) -> Result<(Self, SyntheticSource), &'static str> {
        let route = match requested {
            Some(r) => r.validate(input_channels)?,
            None => ChannelRoute::default_for(input_channels)?,
        };
        let format = Format {
            rate,
            channels: route.output_channels(),
        };
        if !format.valid() {
            return Err("Select an input between 8 and 192 kHz.");
        }
        let (tx, rx) = RingBuffer::new(format.rate as usize * 2);
        let failed = Arc::new(AtomicBool::new(false));
        let atomic_route = Arc::new(AtomicRoute::new(route));
        let generation = atomic_route.load().generation;
        let feed = Feed {
            channels: usize::from(input_channels),
            route: atomic_route.clone(),
            tx,
            failed: failed.clone(),
        };
        Ok((
            Self {
                format,
                input_channels,
                route,
                tracks: Tracks::default(),
                extra: Vec::new(),
                timing: Timing::default(),
                driver: Driver::Synthetic {
                    rx,
                    failed,
                    route: atomic_route,
                    generation,
                },
                after_read: None,
            },
            SyntheticSource { feed },
        ))
    }
}

const INTERRUPTED: &str = "Audio interrupted. Check the input and disk speed.";

fn read_ring(
    rx: &mut Consumer<CapturedFrame>,
    failed: &AtomicBool,
    generation: u32,
    format: Format,
    samples: &mut Vec<f32>,
    extra: Option<&mut Vec<Extra>>,
    timing: &mut Timing,
) -> Result<(), &'static str> {
    if failed.load(Ordering::Acquire) || rx.is_abandoned() {
        return Err(INTERRUPTED);
    }
    drain_ring(rx, generation, format, samples, extra, timing);
    Ok(())
}

fn drain_ring(
    rx: &mut Consumer<CapturedFrame>,
    generation: u32,
    format: Format,
    samples: &mut Vec<f32>,
    mut extra: Option<&mut Vec<Extra>>,
    timing: &mut Timing,
) {
    for _ in 0..rx.slots() {
        let frame = rx.pop().expect("single consumer");
        if frame.generation != generation {
            continue;
        }
        timing.observe(
            &frame,
            samples.len() / usize::from(format.channels),
            format.rate,
        );
        if let Some(out) = &mut extra {
            out.push(frame.extra);
        }
        samples.push(frame.samples[0]);
        if format.channels == 2 {
            samples.push(frame.samples[1]);
        }
    }
}

#[cfg(test)]
pub(crate) struct SyntheticSource {
    feed: Feed,
}

#[cfg(test)]
impl SyntheticSource {
    pub(crate) fn push_f32(&mut self, data: &[f32]) {
        self.feed.push(data);
    }

    pub(crate) fn push_i16(&mut self, data: &[i16]) {
        self.feed.push(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_preserves_first_pair_and_reports_overrun_without_partial_frames() {
        let (tx, mut rx) = RingBuffer::new(2);
        let failed = Arc::new(AtomicBool::new(false));
        let route = Arc::new(AtomicRoute::new(ChannelRoute::default_for(3).unwrap()));
        let mut feed = Feed {
            channels: 3,
            route,
            tx,
            failed: failed.clone(),
        };
        feed.push(&[-16384i16, 8192, 3000]);
        assert!(!failed.load(Ordering::Acquire));
        feed.push(&[1i16; 6]);
        assert!(failed.load(Ordering::Acquire));
        assert_eq!(rx.slots(), 1);
        assert_eq!(rx.pop().unwrap().samples, [-0.5, 0.25]);
    }

    #[test]
    fn a_failed_or_abandoned_ring_yields_only_its_final_selected_prefix_once() {
        for abandon in [false, true] {
            let (mut input, mut source) = Input::synthetic(8000, 3, None).unwrap();
            source.push_f32(&[0.99; 3 * 200]);
            input.set_route(ChannelRoute::mono(2).unwrap()).unwrap();
            source.push_f32(&[-0.25; 30]);
            input
                .set_tracks(Tracks {
                    dry: [3, 0, 0, 0],
                    ..Tracks::default()
                })
                .unwrap();
            source.push_f32(&[0.125, -0.5, 0.75].repeat(800));
            let mut owner = Some(source);
            if abandon {
                drop(owner.take());
            } else {
                owner.as_mut().unwrap().push_f32(&[0.5, -0.25]);
            }
            // Preview and live publication remain strict even with a prefix.
            let mut samples = vec![1.];
            assert_eq!(input.read(&mut samples), Err(INTERRUPTED));
            assert!(samples.is_empty() && input.extra.is_empty());
            assert_eq!(input.read_recorder(&mut samples), Err(INTERRUPTED));
            assert_eq!(samples, vec![-0.5; 800]);
            assert_eq!(input.extra, vec![[0.75, 0., 0., 0., 0.]; 800]);
            assert_eq!(input.read_recorder(&mut samples), Err(INTERRUPTED));
            assert!(samples.is_empty() && input.extra.is_empty());
        }
    }

    #[test]
    fn a_full_ring_does_not_discard_the_accepted_frames_or_append_a_partial_block() {
        let (mut input, mut source) = Input::synthetic(8000, 2, None).unwrap();
        source.push_f32(&[-0.125, 0.5].repeat(15999));
        source.push_f32(&[0.9; 4]);
        let mut samples = vec![];
        assert_eq!(input.read_recorder(&mut samples), Err(INTERRUPTED));
        assert_eq!(samples, [-0.125, 0.5].repeat(15999));
    }

    #[test]
    fn multichannel_routing_selects_arbitrary_pairs_and_discards_stale_frames_on_switch() {
        let initial = ChannelRoute::pair(7, 3).unwrap();
        let (mut input, mut source) = Input::synthetic(48000, 8, Some(initial)).unwrap();
        assert_eq!(input.input_channels(), 8);
        assert_eq!(input.route(), initial);
        assert_eq!(input.format.channels, 2);

        // Interleaved 8-channel frame: ch1..ch8 have distinct values 0.1..0.8.
        let frame8: [f32; 8] = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
        source.push_f32(&frame8);
        let mut out = Vec::new();
        input.read(&mut out).unwrap();
        assert_eq!(out, vec![0.7, 0.3]);

        // Push a stale frame under the old route, then switch to Ch 8 & 5 before reading.
        source.push_f32(&frame8);
        let next = ChannelRoute::pair(8, 5).unwrap();
        assert_eq!(input.set_route(next), Ok(true));
        assert_eq!(input.set_route(next), Ok(false));
        source.push_f32(&frame8);
        input.read(&mut out).unwrap();
        // Stale frame from generation 1 must be discarded; only generation 2 remains.
        assert_eq!(out, vec![0.8, 0.5]);

        // Switch to mono on channel 6 and verify 1-channel interleaved output.
        let mono = ChannelRoute::mono(6).unwrap();
        assert_eq!(input.set_route(mono), Ok(true));
        assert_eq!(input.format.channels, 1);
        source.push_i16(&[0, 0, 0, 0, 0, 16384, 0, 0]);
        input.read(&mut out).unwrap();
        assert_eq!(out, vec![0.5]);

        // Out-of-range channel selections are rejected without altering the active route.
        assert!(input.set_route(ChannelRoute::pair(1, 9).unwrap()).is_err());
        assert_eq!(input.route(), mono);
        assert_eq!(input.format.channels, 1);
    }

    #[test]
    fn tone_input_supports_arbitrary_pair_and_rejects_unavailable_channels() {
        assert!(
            Input::open_with_route(Source::Tone, Some(ChannelRoute::pair(3, 4).unwrap())).is_err()
        );
        let mut input =
            Input::open_with_route(Source::Tone, Some(ChannelRoute::pair(2, 1).unwrap())).unwrap();
        assert_eq!(input.input_channels(), 2);
        assert_eq!(input.format.channels, 2);
        std::thread::sleep(std::time::Duration::from_millis(25));
        let mut samples = Vec::new();
        input.read(&mut samples).unwrap();
        assert!(!samples.is_empty());
        let left_peak = samples
            .iter()
            .step_by(2)
            .copied()
            .map(f32::abs)
            .fold(0.0f32, f32::max);
        let right_peak = samples
            .iter()
            .skip(1)
            .step_by(2)
            .copied()
            .map(f32::abs)
            .fold(0.0f32, f32::max);
        // Swapped: 880 Hz (0.125) on left, 440 Hz (0.25) on right.
        assert!(left_peak > 0.11 && left_peak < 0.14, "{left_peak}");
        assert!(right_peak > 0.23 && right_peak < 0.27, "{right_peak}");
    }

    #[test]
    fn bounded_retire_returns_within_timeout_when_close_blocks() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let started = Instant::now();
        retire_with(
            move || {
                let _ = rx.recv_timeout(Duration::from_secs(5));
            },
            Duration::from_millis(120),
        );
        assert!(started.elapsed() < Duration::from_millis(350));
        let _ = tx.send(());
    }
}
