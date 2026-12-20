//! Opt-in monitor for the recorder and video programme. Only the selected live
//! channels enter this queue. A failed output cannot stop or delay a WAV.
mod drift;

use crate::{ChannelRoute, Command, Format, Session, Source, Status};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, DeviceId, DeviceType, FromSample, InterfaceType, SampleFormat, SizedSample};
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const CHANGED: &str = "Headphones changed or disconnected. Check the output and select it again.";
const STALE: &str = "Monitoring stopped. Check the input and headphone connection.";
const OPEN: &str = "Cannot start these headphones. Check their stereo format and sample rate.";
const STALE_MS: u64 = 250;
// Give a late playback callback room for a pair of large capture blocks.
// The extra slots do not change the startup target or the stale mute.
const BUFFER_MS: usize = 220;
pub const START_PERCENT: u8 = 3;
pub const MAX_PERCENT: u8 = 25;

/// Pinned device identity from an explicit scan. No system-default fallback.
#[derive(Clone, PartialEq)]
pub struct Endpoint {
    id: DeviceId,
    name: String,
    rate: u32,
    sample: SampleFormat,
}

impl Endpoint {
    pub fn name(&self) -> &str {
        &self.name
    }
}

// Some backends (including Core Audio) supply a name but no device type.
// Refuse ambiguous or virtual endpoints. The user must still check the
// physical connection before enabling sound.
fn eligible(id: &str, name: &str, kind: DeviceType, interface: InterfaceType) -> bool {
    let name = name.to_lowercase();
    let id = id.to_lowercase();
    if id.trim().is_empty()
        || name.trim().is_empty()
        || id.contains("default")
        || matches!(id.as_str(), "pulse" | "pipewire" | "jack")
        || [
            "speaker",
            "default",
            "virtual",
            "loopback",
            "aggregate",
            "multi-output",
        ]
        .iter()
        .any(|word| name.contains(word))
        || !matches!(
            interface,
            InterfaceType::Unknown
                | InterfaceType::BuiltIn
                | InterfaceType::Usb
                | InterfaceType::Bluetooth
        )
    {
        return false;
    }
    #[cfg(target_os = "linux")]
    if !(id.starts_with("hw:") || id.starts_with("plughw:")) {
        return false;
    }
    matches!(kind, DeviceType::Headphones | DeviceType::Headset)
        || (kind == DeviceType::Unknown
            && ["headphone", "headset", "earphone", "earbud", "airpods"]
                .iter()
                .any(|word| name.contains(word)))
}

fn identity(device: &Device) -> Option<(DeviceId, String)> {
    let id = device.id().ok()?;
    let info = device.description().ok()?;
    if !eligible(
        id.id(),
        info.name(),
        info.device_type(),
        info.interface_type(),
    ) {
        return None;
    }
    Some((id, info.name().to_owned()))
}

fn describe(device: &Device, rate: u32) -> Option<(Endpoint, cpal::StreamConfig)> {
    let (id, name) = identity(device)?;
    let config = device.default_output_config().ok()?;
    if config.channels() != 2 || config.sample_rate() != rate {
        return None;
    }
    let sample = config.sample_format();
    if !matches!(
        sample,
        SampleFormat::F32
            | SampleFormat::F64
            | SampleFormat::I16
            | SampleFormat::I24
            | SampleFormat::I32
    ) {
        return None;
    }
    let endpoint = Endpoint {
        id,
        name,
        rate,
        sample,
    };
    Some((endpoint, config.into()))
}

/// Run enumeration on a worker. A scan never starts a playback stream.
pub fn outputs(rate: u32) -> Vec<Endpoint> {
    let Ok(devices) = cpal::default_host().output_devices() else {
        return Vec::new();
    };
    let found: Vec<_> = devices
        .filter_map(|d| describe(&d, rate).map(|(e, _)| e))
        .collect();
    found
        .iter()
        .filter(|e| found.iter().filter(|other| other.name == e.name).count() == 1)
        .cloned()
        .collect()
}

struct Control {
    start: Instant,
    stopped: AtomicBool,
    ready: AtomicBool,
    written: AtomicU64,
    played: AtomicU64,
    checked: AtomicU64,
    volume: AtomicU8,
    input_frames: AtomicUsize,
}

impl Control {
    fn clock(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    fn enable(&self) {
        let now = self.clock();
        self.written.store(now, Ordering::Relaxed);
        self.played.store(now, Ordering::Relaxed);
        self.checked.store(now, Ordering::Relaxed);
        self.ready.store(true, Ordering::Release);
    }

    fn live(&self, now: u64) -> bool {
        if !self.ready.load(Ordering::Acquire) || self.stopped() {
            return false;
        }
        if now.saturating_sub(self.written.load(Ordering::Relaxed)) > STALE_MS
            || now.saturating_sub(self.played.load(Ordering::Relaxed)) > STALE_MS
            || now.saturating_sub(self.checked.load(Ordering::Relaxed)) > 1000
        {
            self.stop();
            return false;
        }
        true
    }
}

#[derive(Clone, Copy)]
struct Frame {
    at: u64,
    pair: [f32; 2],
}

pub(crate) struct Feed {
    control: Arc<Control>,
    format: Format,
    route: ChannelRoute,
    tx: Option<Producer<Frame>>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.control.stop();
    }
}

impl Feed {
    pub(crate) fn push(&mut self, format: Format, route: ChannelRoute, samples: &[f32]) {
        if self.format != format || self.route != route {
            self.control.stop();
        }
        let now = self.control.clock();
        if !self.control.live(now) {
            if self.control.stopped() {
                self.tx = None;
            }
            return;
        }
        let Some(tx) = &mut self.tx else { return };
        let channels = usize::from(format.channels);
        if !samples.len().is_multiple_of(channels)
            || samples.len() / channels >= format.rate as usize * 150 / 1000
            || tx.slots() < samples.len() / channels
            || tx.is_abandoned()
        {
            self.control.stop();
            return;
        }
        if !samples.is_empty() {
            self.control
                .input_frames
                .store(samples.len() / channels, Ordering::Relaxed);
        }
        for input in samples.chunks_exact(channels) {
            let pair = [input[0], input[channels - 1]];
            if !pair.iter().all(|x| x.is_finite()) || tx.push(Frame { at: now, pair }).is_err() {
                self.control.stop();
                return;
            }
        }
        if !samples.is_empty() {
            self.control.written.store(now, Ordering::Relaxed);
        }
    }
}

struct Output {
    control: Arc<Control>,
    rx: Consumer<Frame>,
    rate: usize,
    buffering: bool,
    gain: f32,
    playback: drift::Playback,
}

impl Output {
    // Callback uses only the ring, atomics and arithmetic. An underrun
    // re-buffers with silence. A stale packet permanently mutes this stream.
    fn render<T: SizedSample + FromSample<f32>>(&mut self, out: &mut [T], now: u64) {
        out.fill(T::EQUILIBRIUM);
        if !self.control.live(now) {
            return;
        }
        self.control.played.store(now, Ordering::Relaxed);
        if self.rx.is_abandoned() || !out.len().is_multiple_of(2) {
            self.control.stop();
            return;
        }
        if out.is_empty() {
            return;
        }
        let available = self.rx.slots();
        let frames = out.len() / 2;
        if self.buffering {
            if self
                .rx
                .peek()
                .is_ok_and(|frame| now.saturating_sub(frame.at) > STALE_MS)
            {
                self.control.stop();
                return;
            }
            // A camera can deliver two adjacent input blocks together
            // when a frame is late. Leave room for a full missed tick,
            // one output callback and jitter. Small mixer callbacks keep
            // their normal 31 ms startup.
            let packet = self.control.input_frames.load(Ordering::Relaxed);
            let start = (2 * packet + frames + self.rate * 8 / 1000)
                .clamp(self.rate / 32, self.rate * 80 / 1000);
            if available < start {
                return;
            }
        }
        if !self.playback.ready(self.rate, frames, available) {
            self.buffering = true;
            self.gain = 0.;
            return;
        }
        self.buffering = false;
        let target = f32::from(self.control.volume.load(Ordering::Relaxed)) * 0.01;
        let step = 25. / self.rate as f32;
        for pair in out.chunks_exact_mut(2) {
            let Some(samples) = self.playback.next(&mut self.rx, now) else {
                self.control.stop();
                break;
            };
            self.gain += (target - self.gain).clamp(-step, step);
            for (sample, x) in pair.iter_mut().zip(samples) {
                *sample = T::from_sample(x.clamp(-1., 1.) * self.gain);
            }
        }
        if self.control.stopped() {
            out.fill(T::EQUILIBRIUM);
        }
    }

    fn stream<T: SizedSample + FromSample<f32>>(
        mut self,
        device: &Device,
        config: cpal::StreamConfig,
    ) -> Result<cpal::Stream, cpal::Error> {
        let error = self.control.clone();
        device.build_output_stream(
            config,
            move |data: &mut [T], _| self.render(data, self.control.clock()),
            move |_| error.stop(),
            None,
        )
    }

    fn run(self, endpoint: Endpoint) -> Result<(), &'static str> {
        let control = self.control.clone();
        // Use an enumerated endpoint even if it also happens to be the
        // current default. A default stream can follow a new speaker route.
        let device = cpal::default_host()
            .output_devices()
            .map_err(|_| CHANGED)?
            .find(|device| device.id().ok().as_ref() == Some(&endpoint.id))
            .ok_or(CHANGED)?;
        let matched = || describe(&device, endpoint.rate).filter(|(e, _)| e == &endpoint);
        let (_, config) = matched().ok_or(CHANGED)?;
        if control.stopped() {
            return Ok(());
        }
        let stream = match endpoint.sample {
            SampleFormat::F32 => self.stream::<f32>(&device, config),
            SampleFormat::F64 => self.stream::<f64>(&device, config),
            SampleFormat::I16 => self.stream::<i16>(&device, config),
            SampleFormat::I24 => self.stream::<cpal::I24>(&device, config),
            SampleFormat::I32 => self.stream::<i32>(&device, config),
            _ => return Err(OPEN),
        }
        .map_err(|_| OPEN)?;
        // On ALSA a configuration query reopens the PCM, which can now
        // be held exclusively by this stream. Its pinned configuration
        // lasts until close or a stream error.
        let current = || {
            if cfg!(target_os = "linux") {
                identity(&device)
                    .is_some_and(|(id, name)| id == endpoint.id && name == endpoint.name)
            } else {
                matched().is_some()
            }
        };
        if !current() {
            return Err(CHANGED);
        }
        if control.stopped() {
            return Ok(());
        }
        stream.play().map_err(|_| OPEN)?;
        control.enable();
        while control.live(control.clock()) {
            thread::sleep(Duration::from_millis(25));
            let now = control.clock();
            if now.saturating_sub(control.checked.load(Ordering::Relaxed)) >= 250 {
                if !current() {
                    control.stop();
                    return Err(CHANGED);
                }
                control.checked.store(now, Ordering::Relaxed);
            }
        }
        Err(STALE)
    }
}

fn pair(format: Format, route: ChannelRoute) -> (Feed, Output) {
    let rate = format.rate as usize;
    let (tx, rx) = RingBuffer::new(rate * BUFFER_MS / 1000);
    let control = Arc::new(Control {
        start: Instant::now(),
        stopped: AtomicBool::new(false),
        ready: AtomicBool::new(false),
        written: AtomicU64::new(0),
        played: AtomicU64::new(0),
        checked: AtomicU64::new(0),
        volume: AtomicU8::new(START_PERCENT),
        input_frames: AtomicUsize::new(0),
    });
    (
        Feed {
            control: control.clone(),
            format,
            route,
            tx: Some(tx),
        },
        Output {
            control,
            rx,
            rate,
            buffering: true,
            gain: 0.,
            playback: drift::Playback::new(),
        },
    )
}

pub struct Monitor {
    control: Arc<Control>,
    worker: Option<thread::JoinHandle<Result<(), &'static str>>>,
}

/// The generated desk exercises the actual headphone queue and renderer
/// without selecting any device or producing audible output.
#[cfg(feature = "audit-monitor")]
pub struct MonitorAudit {
    control: Arc<Control>,
    worker: Option<thread::JoinHandle<(u64, u64, bool)>>,
}

#[cfg(feature = "audit-monitor")]
impl MonitorAudit {
    pub(crate) fn start(
        format: Format,
        route: ChannelRoute,
        attach: impl FnOnce(Feed) -> Result<(), &'static str>,
    ) -> Result<Self, &'static str> {
        if format.rate != 48000 || format.channels != 2 {
            return Err(STALE);
        }
        let (feed, mut output) = pair(format, route);
        let control = feed.control.clone();
        attach(feed)?;
        let worker = thread::Builder::new()
            .name("Silent monitor check".into())
            .spawn(move || {
                let mut next = Instant::now();
                let mut stereo = false;
                let mut played = 0;
                let mut underruns = 0;
                output.control.enable();
                while !output.control.stopped() {
                    let now = output.control.clock();
                    output.control.checked.store(now, Ordering::Relaxed);
                    let mut block = [0.0f32; 960];
                    output.render(&mut block, now);
                    if !output.buffering {
                        played += 480;
                        stereo |= block
                            .chunks_exact(2)
                            .any(|pair| pair[0] != 0. && pair[1] != 0. && pair[0] != pair[1]);
                    } else if played > 0 {
                        if underruns < 480 * 12 {
                            println!("Monitor rebuffering at {now} ms, {} frames available, last input {} ms ago",
                                output.rx.slots(), now.saturating_sub(output.control.written.load(Ordering::Relaxed)));
                        }
                        underruns += 480;
                    }
                    next += Duration::from_millis(10);
                    thread::sleep(next.saturating_duration_since(Instant::now()));
                }
                (played, underruns, stereo)
            })
            .map_err(|_| OPEN)?;
        Ok(Self {
            control,
            worker: Some(worker),
        })
    }

    pub fn finish(mut self) -> Result<(u64, u64, bool), &'static str> {
        let stopped = self.control.stopped();
        self.control.stop();
        let counts = self.worker.take().unwrap().join().map_err(|_| STALE)?;
        if stopped { Err(STALE) } else { Ok(counts) }
    }
}

#[cfg(feature = "audit-monitor")]
impl Drop for MonitorAudit {
    fn drop(&mut self) {
        self.control.stop();
    }
}

impl Monitor {
    /// Call only after explicit operator selection and confirmation.
    pub fn start(session: &Session, endpoint: Endpoint) -> Result<Self, &'static str> {
        let status = session.status();
        let format = status.format.ok_or(STALE)?;
        let route = status.route.ok_or(STALE)?;
        if !fresh(session, &status) || endpoint.rate != format.rate {
            return Err(STALE);
        }
        Self::open(format, route, endpoint, |feed| {
            session
                .commands
                .try_send(Command::Headphones(feed))
                .map_err(|_| STALE)
        })
    }

    pub(crate) fn open(
        format: Format,
        route: ChannelRoute,
        endpoint: Endpoint,
        attach: impl FnOnce(Feed) -> Result<(), &'static str>,
    ) -> Result<Self, &'static str> {
        if endpoint.rate != format.rate {
            return Err(STALE);
        }
        let (feed, output) = pair(format, route);
        let control = feed.control.clone();
        attach(feed)?;
        let worker = thread::Builder::new()
            .name("Studio headphones".into())
            .spawn(move || output.run(endpoint))
            .map_err(|_| OPEN)?;
        Ok(Self {
            control,
            worker: Some(worker),
        })
    }

    pub fn volume(&self, percent: u8) {
        self.control
            .volume
            .store(percent.min(MAX_PERCENT), Ordering::Relaxed);
    }

    pub fn poll(&mut self, session: &Session, status: &Status) -> Result<bool, &'static str> {
        self.poll_input(fresh(session, status))
    }

    pub fn poll_input(&mut self, fresh: bool) -> Result<bool, &'static str> {
        if !fresh {
            self.control.stop();
        }
        if self
            .worker
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
        {
            self.control.stop();
            let result = self.worker.take().unwrap().join().unwrap_or(Err(OPEN));
            return Err(result.err().unwrap_or(STALE));
        }
        if self.control.stopped() {
            return Err(STALE);
        }
        Ok(self.control.ready.load(Ordering::Acquire))
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.control.stop();
    }
}

fn fresh(session: &Session, status: &Status) -> bool {
    matches!(session.source, Source::Device { .. })
        && !session.stopping()
        && !status.done
        && status.error.is_none()
        && status
            .last_frame
            .is_some_and(|t| t.elapsed() <= Duration::from_millis(STALE_MS))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: Format = Format {
        rate: 8_000,
        channels: 2,
    };
    const ROUTE: ChannelRoute = ChannelRoute::Pair { left: 1, right: 2 };

    #[test]
    fn only_recognised_non_default_headphone_endpoints_qualify() {
        let id = "hw:card,0";
        let named = |name| eligible(id, name, DeviceType::Unknown, InterfaceType::Unknown);
        assert!(named("External Headphones"));
        assert!(!named("Studio monitors"));
        assert!(!named("Speakers and headphones"));
        assert!(!named("Loopback headphones"));
        assert!(eligible(id, "USB", DeviceType::Headset, InterfaceType::Usb));
        assert!(!eligible(
            id,
            "Headphones",
            DeviceType::Speaker,
            InterfaceType::Unknown
        ));
        assert!(!eligible(
            id,
            "Headset",
            DeviceType::Headphones,
            InterfaceType::Virtual
        ));
        for id in [
            "",
            "default",
            "sysdefault:CARD=headphones",
            "pulse",
            "pipewire",
        ] {
            assert!(!eligible(
                id,
                "Headset",
                DeviceType::Headset,
                InterfaceType::Usb
            ));
        }
    }

    #[test]
    fn monitor_absorbs_a_late_video_callback_without_losing_the_mix() {
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let (mut feed, mut output) = pair(format, ROUTE);
        feed.control.enable();
        let input = [0.5, -0.25].repeat(1600);
        let mut started = false;
        for tick in 0..=15 {
            // Skip the tick at 100 ms, deliver it with the next block.
            let count = match tick {
                0 | 4 | 7 => 1,
                14 => 2,
                _ => 0,
            };
            for _ in 0..count {
                feed.push(format, ROUTE, &input);
            }
            let mut block = [0.0f32; 960];
            output.render(&mut block, tick * 10);
            if started {
                assert!(!output.buffering, "underrun at tick {tick}");
            }
            if !output.buffering {
                started = true;
                assert!(
                    block
                        .chunks_exact(2)
                        .all(|pair| pair[0] > 0. && pair[1] < 0.)
                );
            }
        }
        assert!(started && !feed.control.stopped());
    }

    #[test]
    fn no_pre_activation_samples_volume_is_limited_and_dropping_monitor_mutes() {
        let (mut feed, mut output) = pair(FORMAT, ROUTE);
        let monitor = Monitor {
            control: feed.control.clone(),
            worker: None,
        };
        let mut out = [1_f32; 256];
        feed.push(FORMAT, ROUTE, &[1., -1.].repeat(500));
        output.render(&mut out, 0);
        assert_eq!(out, [0.; 256]);
        assert_eq!(output.rx.slots(), 0);
        feed.control.enable();
        for _ in 0..4 {
            feed.push(FORMAT, ROUTE, &[0.5, -2.].repeat(128));
        }
        output.render(&mut out, 1);
        assert!(out[0] > 0. && out[0] < 0.015);
        assert_eq!(out[254..], [0.015, -0.03]);
        monitor.volume(100);
        output.render(&mut out, 1);
        assert_eq!(out[254..], [0.125, -0.25]);
        drop(monitor);
        output.render(&mut out, 1);
        assert_eq!(out, [0.; 256]);
    }

    #[test]
    fn mono_reaches_both_sides_and_underrun_produces_digital_silence() {
        let format = Format {
            channels: 1,
            ..FORMAT
        };
        let route = ChannelRoute::Mono(3);
        let (mut feed, mut output) = pair(format, route);
        feed.control.enable();
        let mut out = [7_i16; 512];
        feed.push(format, route, &[0.5; 256]);
        output.render(&mut out, 1);
        assert_eq!(out, [0; 512], "allow for the next large input burst");
        for _ in 0..2 {
            feed.push(format, route, &[0.5; 256]);
        }
        for _ in 0..2 {
            output.render(&mut out, 1);
            assert!(out.chunks_exact(2).all(|p| p[0] == p[1] && p[0] > 0));
        }
        output.render(&mut out, 1);
        assert_eq!(out, [0; 512]);
        assert!(!feed.control.stopped());
    }

    #[test]
    fn route_change_nonfinite_data_queue_pressure_and_stale_streams_latch_off() {
        for fault in 0..7 {
            let (mut feed, mut output) = pair(FORMAT, ROUTE);
            feed.control.enable();
            feed.push(FORMAT, ROUTE, &[0.5; 512]);
            let mut now = feed.control.clock();
            match fault {
                0 => feed.push(FORMAT, ChannelRoute::Mono(1), &[0.5]),
                1 => feed.push(FORMAT, ROUTE, &[f32::NAN, 0.5]),
                2 => feed.push(FORMAT, ROUTE, &[0.5; 2400]),
                3 => feed.push(FORMAT, ROUTE, &[0.5]),
                4 => drop(feed),
                5 => now += STALE_MS + 1,
                _ => {
                    now += STALE_MS + 1;
                    feed.control.written.store(now, Ordering::Relaxed);
                    feed.control.played.store(now, Ordering::Relaxed);
                }
            }
            let mut out = [1_f32; 256];
            output.render(&mut out, now);
            assert_eq!(out, [0.; 256]);
            assert!(output.control.stopped());
            output.render(&mut out, now);
            assert_eq!(out, [0.; 256]);
        }
    }

    #[test]
    fn failed_monitor_cannot_break_a_recording_or_change_its_samples() {
        use crate::{CheckOptions, Input, PreRoll};
        use std::fs;
        let (input, mut source) = Input::synthetic(FORMAT.rate, 2, None).unwrap();
        let mut session = Session::check_synthetic(input, CheckOptions::default());
        let wait = |session: &Session, ready: fn(&Status) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                let status = session.status();
                if ready(&status) {
                    return status;
                }
                assert!(Instant::now() < deadline && !status.done);
                thread::sleep(Duration::from_millis(2));
            }
        };
        source.push_f32(&[0.1; 256]);
        wait(&session, |s| s.format.is_some());
        // Attach directly to a synthetic session without opening a device.
        let (feed, output) = pair(FORMAT, ROUTE);
        assert!(session.commands.try_send(Command::Headphones(feed)).is_ok());
        session.set_preroll(PreRoll::Seconds15).unwrap();
        wait(&session, |s| s.preroll.enabled());
        session.record(std::env::temp_dir()).unwrap();
        wait(&session, |s| s.directory.is_some());
        output.control.enable();
        let signal = [0.5, -0.5].repeat(1600);
        source.push_f32(&signal);
        wait(&session, |s| s.frames >= 1600);
        assert!(output.control.stopped());
        source.push_f32(&signal);
        session.stop().unwrap();
        let saved = wait(&session, |s| s.done);
        let dir = saved.directory.unwrap();
        let wav = fs::read(dir.join("Audio-001.wav")).unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(saved.error, None);
        assert_eq!(saved.frames, 3200);
        assert_eq!(&wav[60..], [0, 0, 64, 0, 0, 192].repeat(3200));
    }
}
