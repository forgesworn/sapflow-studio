//! One serial owner selects and mixes the programme. Its stereo samples are
//! shared by the movie, broadcast, WAV, backup and optional headphones.
//! Only explicitly selected dry inputs can reach independent local writers.
use crate::{
    ChannelRoute, Drive, Format, Input, PreRoll, PreRollBuffer, STEMS, TrackStatus, Tracks,
    WavProgress, WavQueue,
    headphones::{Endpoint, Feed, Monitor},
    tracks::{Extra, Writers},
};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const CHANGED: &str = "Audio input changed. Check the device and reopen preview.";
const WAIT: &str = "Wait for the new soundcheck before recording.";
const WORKER: &str = "Cannot open the extra audio writer. Check the drive or disable extra tracks.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mix {
    pub route: ChannelRoute,
    pub tracks: Tracks,
    pub preroll: PreRoll,
}

impl Mix {
    pub fn new(channels: u16) -> Result<Self, &'static str> {
        Ok(Self {
            route: ChannelRoute::default_for(channels)?,
            tracks: Tracks::default(),
            preroll: PreRoll::Off,
        })
    }

    pub fn validate(self, channels: u16) -> Result<(), &'static str> {
        if matches!(self.route, ChannelRoute::Pair {left,right} if left == right) {
            return Err("Choose different left and right inputs or select Dual mono.");
        }
        self.tracks.validate(self.route, channels)
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Status {
    pub mix: Option<Mix>,
    pub input_channels: u16,
    pub rate: u32,
    pub pending: bool,
    pub last_frame: Option<Instant>,
    pub peaks: [f32; STEMS + 1],
    /// Main left, main right and audience, before headroom or mixing.
    pub raw_clips: [bool; 3],
    pub audience_error: bool,
    pub preroll_frames: u64,
    pub preroll_saved: Option<bool>,
    pub tracks: TrackStatus,
    pub saving: bool,
}

impl Status {
    pub fn fresh(self) -> bool {
        !self.pending
            && self
                .last_frame
                .is_some_and(|t| t.elapsed() <= Duration::from_millis(250))
    }

    fn format(self) -> Format {
        Format {
            rate: self.rate,
            channels: 2,
        }
    }
}

enum Command {
    Mix(Mix),
    Listen(Feed),
    Reset,
}

/// Owned by the desk. Waiting for file finalisation never blocks capture.
pub struct Control {
    tx: SyncSender<Command>,
    snapshot: Arc<Mutex<Status>>,
    pending: Arc<AtomicBool>,
    task: Mutex<Option<JoinHandle<()>>>,
}

pub struct Mixer {
    rx: Receiver<Command>,
    snapshot: Arc<Mutex<Status>>,
    pending: Arc<AtomicBool>,
    state: Status,
    ring: Option<PreRollBuffer>,
    phones: Option<Feed>,
    extra: Vec<Extra>,
    switching: bool,
    recording: bool,
}

pub fn programme() -> (Control, Mixer) {
    let (tx, rx) = mpsc::sync_channel(4);
    let snapshot = Arc::new(Mutex::new(Status::default()));
    let pending = Arc::new(AtomicBool::new(false));
    (
        Control {
            tx,
            snapshot: snapshot.clone(),
            pending: pending.clone(),
            task: Mutex::default(),
        },
        Mixer {
            rx,
            snapshot,
            pending,
            state: Status::default(),
            ring: None,
            phones: None,
            extra: Vec::new(),
            switching: false,
            recording: false,
        },
    )
}

impl Control {
    pub fn status(&self) -> Status {
        let mut task = self.task.lock().unwrap();
        if task.as_ref().is_some_and(JoinHandle::is_finished)
            && task.take().unwrap().join().is_err()
        {
            let mut s = self.snapshot.lock().unwrap();
            if let Some(mix) = s.mix {
                s.tracks.report_failed = mix.tracks.active();
                if mix.preroll.enabled() && s.preroll_saved.is_none() {
                    s.preroll_saved = Some(false);
                }
            }
        }
        let pending = self.pending.load(Ordering::Acquire);
        let mut s = *self.snapshot.lock().unwrap();
        s.pending = pending;
        s.saving = task.is_some();
        s
    }

    pub fn reset_meters(&self) {
        let _ = self.tx.try_send(Command::Reset);
    }

    pub fn select(&mut self, mix: Mix) -> Result<(), &'static str> {
        let s = self.status();
        mix.validate(s.input_channels)?;
        if s.pending || s.saving {
            return Err(WAIT);
        }
        if s.mix == Some(mix) {
            return Ok(());
        }
        self.pending.store(true, Ordering::Release);
        self.tx.try_send(Command::Mix(mix)).map_err(|_| {
            self.pending.store(false, Ordering::Release);
            CHANGED
        })
    }

    pub(super) fn attach_monitor(&self, feed: Feed) -> Result<(), &'static str> {
        self.tx
            .try_send(Command::Listen(feed.for_programme()))
            .map_err(|_| CHANGED)
    }

    #[cfg(feature = "audit-monitor")]
    pub fn audit_monitor(&self) -> Result<crate::headphones::MonitorAudit, &'static str> {
        let s = self.status();
        if !s.fresh() {
            return Err(WAIT);
        }
        crate::headphones::MonitorAudit::start(s.format(), s.mix.ok_or(WAIT)?.route, |feed| {
            self.attach_monitor(feed)
        })
    }

    pub fn monitor(&self, endpoint: Endpoint) -> Result<Monitor, &'static str> {
        let s = self.status();
        if !s.fresh() {
            return Err(WAIT);
        }
        Monitor::open(s.format(), s.mix.ok_or(WAIT)?.route, endpoint, |feed| {
            self.attach_monitor(feed)
        })
    }

    pub fn ready(&self) -> Result<(), &'static str> {
        let s = self.status();
        if s.pending || s.mix.is_none() || s.saving {
            return Err(WAIT);
        }
        Ok(())
    }

    /// Open both WAVs before creating any dry writer or consuming the
    /// preview. A failed open must permit a clean retry on another drive.
    pub fn open_recording(
        &mut self,
        dir: &Path,
        generated: bool,
        backup: Option<&Path>,
    ) -> Result<(WavQueue, WavProgress, Option<Extras>), &'static str> {
        self.ready()?;
        let (queue, progress) =
            WavQueue::camera_with_backup(dir, self.status().format(), generated, backup)?;
        match self.prepare(dir) {
            Ok(extras) => Ok((queue, progress, extras)),
            Err(reason) => {
                queue.close(false);
                Err(reason)
            }
        }
    }

    fn prepare(&mut self, dir: &Path) -> Result<Option<Extras>, &'static str> {
        self.ready()?;
        let s = self.status();
        let mix = s.mix.ok_or(WAIT)?;
        if !mix.preroll.enabled() && !mix.tracks.active() {
            return Ok(None);
        }
        let snapshot = self.snapshot.clone();
        let private = dir.join("Pre-roll");
        let protect = Arc::new(AtomicBool::new(false));
        let pressure = protect.clone();
        // The first accepted live block transfers the optional private
        // preview. Closing the take transfers the dry writers. Even if
        // saving earlier audio is slow both messages fit without waiting.
        let (tx, rx) = mpsc::sync_channel(2);
        let worker = thread::Builder::new()
            .name("Studio local audio".into())
            .spawn(move || {
                let mut private_status = mix.preroll.enabled().then_some((0, false));
                let mut report_expected = mix.tracks.active();
                for message in rx {
                    match message {
                        Finish::PreRoll(ring) => {
                            let frames = ring.frames();
                            let ok = !pressure.load(Ordering::Relaxed)
                                && frames > 0
                                && ring.save_local(&private, &pressure).is_ok();
                            private_status = Some((frames, ok));
                            snapshot.lock().unwrap().preroll_saved = Some(ok);
                        }
                        Finish::Tracks(writers, fault) => {
                            let tracks = writers.finish_with_private_audio(fault, private_status);
                            snapshot.lock().unwrap().tracks = tracks;
                            report_expected = false;
                        }
                    }
                }
                let mut s = snapshot.lock().unwrap();
                s.tracks.report_failed |= report_expected;
                s.preroll_saved = private_status.map(|(_, ok)| ok);
            })
            .map_err(|_| WORKER)?;
        // No result from an earlier abandoned attempt belongs to this take.
        {
            let mut current = self.snapshot.lock().unwrap();
            current.tracks = TrackStatus::default();
            current.preroll_saved = None;
        }
        *self.task.lock().unwrap() = Some(worker);
        Ok(Some(Extras {
            tx: Some(tx),
            protect,
            writers: mix
                .tracks
                .active()
                .then(|| Writers::start(dir, mix.route, mix.tracks, s.rate)),
            ring: None,
            staged: Vec::new(),
            fault: false,
        }))
    }
}

enum Finish {
    PreRoll(PreRollBuffer),
    Tracks(Writers, bool),
}

/// Staged inputs are committed only when the same block has reached the WAV.
/// A failed primary or full stem queue never suspends the movie or broadcast.
pub struct Extras {
    protect: Arc<AtomicBool>,
    tx: Option<SyncSender<Finish>>,
    writers: Option<Writers>,
    ring: Option<PreRollBuffer>,
    staged: Vec<Extra>,
    fault: bool,
}

impl Extras {
    pub fn accepted(&mut self, drive: Drive, padding: usize, frames: usize) {
        let protect = drive.protect_master();
        if protect {
            self.protect.store(true, Ordering::Relaxed);
        }
        if let Some(ring) = self.ring.take()
            && let Some(tx) = &self.tx
        {
            let _ = tx.try_send(Finish::PreRoll(ring));
            if self.writers.is_none() {
                self.tx = None;
            }
        }
        if let Some(writers) = &mut self.writers {
            let reason = drive.dry_stop_reason().or_else(|| {
                (frames != self.staged.len() || padding > 12000).then_some("alignment")
            });
            if reason.is_none() && padding > 0 {
                writers.push(&vec![[0.; STEMS + 1]; padding], None, 0);
            }
            writers.push(&self.staged, reason, 0);
            self.staged.clear();
        }
    }

    pub fn close(&mut self, clean: bool) {
        if !clean && self.tx.is_some() {
            self.protect.store(true, Ordering::Relaxed);
        }
        if let Some(mut writers) = self.writers.take()
            && let Some(tx) = self.tx.take()
        {
            writers.close(clean);
            let _ = tx.try_send(Finish::Tracks(writers, self.fault));
        }
        self.tx = None;
    }
}

impl Drop for Extras {
    fn drop(&mut self) {
        self.close(false);
    }
}

impl Mixer {
    fn clear_meters(&mut self) {
        self.state.audience_error = false;
        self.state.raw_clips.fill(false);
        self.state.peaks.fill(0.);
    }

    fn begin(&mut self, channels: u16, rate: u32, recording: bool) -> Result<Mix, &'static str> {
        if self.state.mix.is_none() {
            self.state.input_channels = channels;
            self.state.rate = rate;
            self.state.mix = Some(Mix::new(channels)?);
        }
        if channels != self.state.input_channels
            || rate != self.state.rate
            || !self.state.format().valid()
        {
            return Err(CHANGED);
        }
        if recording && !self.recording {
            // Discard preview warnings before observing the first live block.
            self.clear_meters();
        }
        self.recording = recording;
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                Command::Mix(mix) => {
                    if recording {
                        return Err(WAIT);
                    }
                    mix.validate(channels)?;
                    self.phones = None;
                    self.switching = true;
                    self.state.mix = Some(mix);
                    self.clear_meters();
                    self.state.preroll_frames = 0;
                    self.ring = mix
                        .preroll
                        .enabled()
                        .then(|| PreRollBuffer::new(self.state.format(), mix.preroll));
                }
                Command::Listen(feed) => self.phones = Some(feed),
                Command::Reset if !recording => self.clear_meters(),
                Command::Reset => (),
            }
        }
        self.state.mix.ok_or(CHANGED)
    }

    /// Interleaved raw input, used by AVFoundation and the synthetic source.
    /// Returns true when the caller should reset its old meter history.
    pub fn process(
        &mut self,
        raw: &[f32],
        channels: u16,
        rate: u32,
        out: &mut Vec<f32>,
        recording: bool,
        extras: Option<&mut Extras>,
    ) -> Result<bool, &'static str> {
        self.process_timed(raw, Format { channels, rate }, out, recording, extras, None)
    }

    /// The native session can measure the age of the first sample on its
    /// own capture clock. This affects headphone safety only. Never trim,
    /// delay or resample the programme, master, dry tracks or pre-roll.
    pub fn process_timed(
        &mut self,
        raw: &[f32],
        Format { channels, rate }: Format,
        out: &mut Vec<f32>,
        recording: bool,
        extras: Option<&mut Extras>,
        age: Option<Duration>,
    ) -> Result<bool, &'static str> {
        let mix = self.begin(channels, rate, recording)?;
        if !raw.len().is_multiple_of(usize::from(channels)) || raw.is_empty() {
            return Err(CHANGED);
        }
        let timing = age.map(|age| {
            let frames = raw.len() / usize::from(channels);
            // A timestamp earlier than a full buffer must not put later
            // samples in the future. Clamp a wildly old driver timestamp
            // well beyond the stale limit before subtracting from Instant.
            let span = Duration::from_secs_f64(frames as f64 / f64::from(rate));
            let age = age.max(span).min(Duration::from_secs(1));
            crate::input::Timing {
                largest_callback: frames,
                started: Instant::now().checked_sub(age),
            }
        });
        let (l, r) = mix.route.zero_based();
        self.extra.clear();
        out.clear();
        for input in raw.chunks_exact(usize::from(channels)) {
            out.extend([input[usize::from(l)], input[usize::from(r)]]);
            if mix.tracks.active() {
                let mut extra = [0.; STEMS + 1];
                for (slot, ch) in mix.tracks.dry.into_iter().enumerate() {
                    if ch != 0 {
                        extra[slot] = input[usize::from(ch - 1)];
                    }
                }
                if let Some(mic) = mix.tracks.audience {
                    extra[STEMS] = input[usize::from(mic.channel - 1)];
                }
                self.extra.push(extra);
            }
        }
        self.finish(mix, out, recording, extras, timing.as_ref())
    }

    /// CPAL selects only the requested inputs in its callback. After a change,
    /// the tagged ring discards all frames belonging to the previous route.
    pub fn read_device(
        &mut self,
        input: &mut Input,
        out: &mut Vec<f32>,
        recording: bool,
        extras: Option<&mut Extras>,
    ) -> Result<bool, &'static str> {
        let previous = self.state.mix;
        let mix = self.begin(input.input_channels(), input.format.rate, recording)?;
        if previous != Some(mix) {
            input.set_route(mix.route)?;
            input.set_tracks(mix.tracks)?;
        }
        input.read(out)?;
        if out.is_empty() {
            return Ok(false);
        }
        if input.format.channels == 1 {
            let frames = out.len();
            out.resize(frames * 2, 0.);
            for i in (0..frames).rev() {
                let mono = out[i];
                out[2 * i] = mono;
                out[2 * i + 1] = mono;
            }
        }
        std::mem::swap(&mut input.extra, &mut self.extra);
        self.finish(mix, out, recording, extras, Some(&input.timing))
    }

    fn finish(
        &mut self,
        mix: Mix,
        out: &mut [f32],
        recording: bool,
        mut extras: Option<&mut Extras>,
        timing: Option<&crate::input::Timing>,
    ) -> Result<bool, &'static str> {
        if mix.tracks.active() && self.extra.len() != out.len() / 2 {
            return Err(CHANGED);
        }
        for pair in out.chunks_exact(2) {
            if !pair[0].is_finite() || !pair[1].is_finite() {
                return Err(CHANGED);
            }
            self.state.raw_clips[0] |= pair[0].abs() >= 1.;
            self.state.raw_clips[1] |= pair[1].abs() >= 1.;
        }
        for level in &mut self.state.peaks {
            *level *= 0.9;
        }
        for raw in &self.extra {
            for (peak, sample) in self.state.peaks.iter_mut().zip(raw) {
                if sample.is_finite() {
                    *peak = peak.max(sample.abs());
                }
            }
            self.state.raw_clips[2] |= raw[STEMS].is_finite() && raw[STEMS].abs() >= 1.;
        }
        let fault = mix.tracks.blend(self.state.format(), out, &self.extra);
        self.state.audience_error |= fault;
        if let Some(feed) = &mut self.phones {
            #[cfg(feature = "audit-monitor")]
            if recording {
                feed.mark_recording();
            }
            if let Some(timing) = timing {
                feed.push_buffered(self.state.format(), mix.route, out, timing);
            } else {
                feed.push(self.state.format(), mix.route, out);
            }
        }
        if recording {
            if let Some(aux) = extras.as_deref_mut() {
                if self.ring.is_some() {
                    aux.ring = self.ring.take();
                }
                if let Some(writers) = &aux.writers {
                    self.state.tracks.failed = writers.failed();
                    aux.fault |= fault;
                    std::mem::swap(&mut self.extra, &mut aux.staged);
                }
            }
        } else if let Some(ring) = &mut self.ring {
            ring.push(out);
            self.state.preroll_frames = ring.frames();
        }
        self.state.last_frame = Some(Instant::now());
        let changed = self.switching;
        // UI contention may delay a meter update, never an audio block.
        if let Ok(mut s) = self.snapshot.try_lock() {
            self.state.preroll_saved = s.preroll_saved;
            if extras.is_none() && recording {
                self.state.tracks = s.tracks;
            }
            *s = self.state;
            if self.switching {
                self.pending.store(false, Ordering::Release);
                self.switching = false;
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Audience, pcm24};
    use std::{fs, path::PathBuf};

    const RAW: [f32; 6] = [0.5, -0.3, -0.5, 0.25, -0.75, 0.125];
    const MUSIC: Mix = Mix {
        route: ChannelRoute::Pair { left: 4, right: 3 },
        tracks: Tracks {
            dry: [1, 3, 5, 6],
            dry_names: [crate::StemName::EMPTY; crate::STEMS],
            audience: Some(Audience {
                channel: 6,
                db: -12,
            }),
        },
        preroll: PreRoll::Off,
    };

    struct Local(PathBuf);
    impl Local {
        fn create(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("studio-programme-{}-{name}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn check(&self, dir: &str, samples: &[f32]) {
            let bytes = fs::read(self.0.join(dir).join("Audio-001.wav")).unwrap();
            let mut expected = Vec::new();
            pcm24(samples, &mut expected);
            assert_eq!(&bytes[60..60 + expected.len()], &expected);
            assert_eq!(bytes.len(), 60 + expected.len().next_multiple_of(2));
        }
    }
    impl Drop for Local {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn done(control: &Control) -> Status {
        let end = Instant::now() + Duration::from_secs(5);
        while control.status().saving {
            assert!(Instant::now() < end);
            thread::yield_now();
        }
        control.status()
    }

    fn preview(mix: Mix) -> (Control, Mixer, Vec<f32>) {
        let (mut c, mut p) = programme();
        let mut out = Vec::new();
        assert!(c.ready().is_err());
        assert!(!p.process(&RAW, 6, 48000, &mut out, false, None).unwrap());
        assert_eq!(&out, &RAW[..2]);
        c.select(mix).unwrap();
        assert!(c.ready().is_err() && c.status().pending);
        assert!(p.process(&RAW, 6, 48000, &mut out, false, None).unwrap());
        assert!(!c.status().pending && c.status().fresh());
        (c, p, out)
    }

    #[test]
    fn stereo_mix_uses_selected_channels_and_dry_files_follow_the_master() {
        let dir = Local::create("six");
        let (mut c, mut p, mut out) = preview(MUSIC);
        let gain = 10f32.powf(-12. / 20.);
        assert_eq!(out, [0.25, -0.5].map(|v| (v + gain * 0.125) / (1. + gain)));
        assert_eq!(c.status().peaks, [0.5, 0.5, 0.75, 0.125, 0.125]);
        let mut aux = c.prepare(&dir.0).unwrap().unwrap();
        // Simulate a block older than the movie's first frame. The next
        // staging call must replace it, without shifting any dry channel.
        p.process(&[1.; 6], 6, 48000, &mut out, true, Some(&mut aux))
            .unwrap();
        for _ in 0..2 {
            p.process(&RAW, 6, 48000, &mut out, true, Some(&mut aux))
                .unwrap();
            aux.accepted(Drive::default(), 1, 1);
        }
        aux.close(true);
        let report = done(&c);
        assert_eq!(report.tracks.saved, 4);
        assert_eq!(report.tracks.failed, 0);
        assert!(!report.tracks.report_failed);
        for channel in MUSIC.tracks.dry {
            let sample = RAW[(channel - 1) as usize];
            dir.check(
                &format!("Dry channel {channel:02}"),
                &[0., sample, 0., sample],
            );
        }
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 5);
        let meta: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.0.join("Channels.json")).unwrap()).unwrap();
        assert_eq!(meta["audience"]["input"], 6);
        assert_eq!(meta["dry_backup"], false);
    }

    #[test]
    fn pre_roll_is_private_trimmed_and_cleared_on_selection_change() {
        let dir = Local::create("private");
        let mut mix = Mix {
            preroll: PreRoll::Seconds15,
            ..Mix::new(6).unwrap()
        };
        let (mut c, mut p, mut out) = preview(mix);
        assert_eq!(c.status().preroll_frames, 1);
        mix.route = ChannelRoute::Mono(4);
        c.select(mix).unwrap();
        p.process(&RAW, 6, 48000, &mut out, false, None).unwrap();
        assert_eq!(c.status().preroll_frames, 1);
        assert_eq!(out, [0.25, 0.25]);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
        let mut aux = c.prepare(&dir.0).unwrap().unwrap();
        p.process(&[0.7; 6], 6, 48000, &mut out, true, Some(&mut aux))
            .unwrap();
        assert_eq!(out, [0.7, 0.7]);
        aux.accepted(Drive::default(), 0, 1);
        assert_eq!(done(&c).preroll_saved, Some(true));
        dir.check("Pre-roll", &[0.25, 0.25]);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn queue_pressure_or_aborted_take_cannot_claim_extra_files_saved() {
        let dir = Local::create("pressure");
        let (mut c, mut p, mut out) = preview(MUSIC);
        let mut aux = c.prepare(&dir.0).unwrap().unwrap();
        p.process(&RAW, 6, 48000, &mut out, true, Some(&mut aux))
            .unwrap();
        aux.accepted(
            Drive {
                pending_ms: 1000,
                ..Drive::default()
            },
            0,
            1,
        );
        p.process(&RAW, 6, 48000, &mut out, true, Some(&mut aux))
            .unwrap();
        aux.accepted(Drive::default(), 0, 1);
        aux.close(true);
        assert_eq!(done(&c).tracks.failed, 4);
        let mix = Mix {
            preroll: PreRoll::Seconds15,
            ..Mix::new(6).unwrap()
        };
        let (mut c, _, _) = preview(mix);
        drop(c.prepare(&dir.0).unwrap());
        assert_eq!(done(&c).preroll_saved, Some(false));
        assert!(!dir.0.join("Pre-roll").exists());
    }

    #[test]
    fn dry_report_keeps_the_first_reason_and_prefix_even_when_the_take_later_fails() {
        for (drive, count, expected) in [
            (
                Drive {
                    pending_ms: 1000,
                    ..Drive::default()
                },
                1,
                "master_backlog",
            ),
            (
                Drive {
                    low_seconds: Some(5),
                    ..Drive::default()
                },
                1,
                "master_low_space",
            ),
            (
                Drive {
                    failed: true,
                    ..Drive::default()
                },
                1,
                "master_failed",
            ),
            (
                Drive {
                    overflow: true,
                    failed: true,
                    ..Drive::default()
                },
                1,
                "master_overflow",
            ),
            (Drive::default(), 2, "alignment"),
        ] {
            let dir = Local::create("dry-report");
            let (mut c, mut p, mut out) = preview(MUSIC);
            let mut aux = c.prepare(&dir.0).unwrap().unwrap();
            for (pressure, frames) in [
                (Drive::default(), 1),
                (drive, count),
                (
                    Drive {
                        pending_ms: 3000,
                        ..Drive::default()
                    },
                    1,
                ),
            ] {
                p.process(&RAW, 6, 48000, &mut out, true, Some(&mut aux))
                    .unwrap();
                aux.accepted(pressure, 0, frames);
            }
            aux.close(false);
            assert_eq!(done(&c).tracks.failed, 4);
            let report: serde_json::Value =
                serde_json::from_slice(&fs::read(dir.0.join("Channels.json")).unwrap()).unwrap();
            let tracks = report["dry_tracks"].as_array().unwrap();
            assert_eq!(tracks.len(), 4);
            for track in tracks {
                assert_eq!(track["frames"], 1);
                assert_eq!(track["accepted_frames"], 1);
                assert_eq!(track["stop_reason"], expected);
                assert_eq!(track["complete"], false);
            }
        }
    }

    #[test]
    fn failed_master_open_does_not_arm_extras_or_taint_the_retry() {
        let first = Local::create("blocked-wav");
        let next = Local::create("retry-wav");
        let mix = Mix {
            preroll: PreRoll::Seconds15,
            ..MUSIC
        };
        let (mut c, mut p, mut out) = preview(mix);
        fs::write(first.0.join("Audio-001.wav"), b"existing").unwrap();
        assert!(c.open_recording(&first.0, true, None).is_err());
        let status = c.status();
        assert!(!status.saving && status.preroll_saved.is_none());
        assert_eq!(status.tracks, TrackStatus::default());
        assert_eq!(status.preroll_frames, 1);
        assert_eq!(fs::read_dir(&first.0).unwrap().count(), 1);

        let (mut wav, progress, aux) = c.open_recording(&next.0, true, None).unwrap();
        let mut aux = aux.unwrap();
        p.process(&RAW, 6, 48000, &mut out, true, Some(&mut aux))
            .unwrap();
        aux.accepted(wav.push(out).unwrap(), 0, 1);
        wav.close(true);
        aux.close(true);
        let status = done(&c);
        assert_eq!(status.tracks.saved, 4);
        assert_eq!(status.preroll_saved, Some(true));
        assert_eq!(progress.wait().0, Ok(1));
    }

    #[test]
    fn private_folder_failure_never_overwrites_files_or_interrupts_dry_channels() {
        let dir = Local::create("unavailable");
        let private = dir.0.join("Pre-roll");
        fs::write(&private, b"existing").unwrap();
        let mix = Mix {
            preroll: PreRoll::Seconds15,
            ..MUSIC
        };
        let (mut c, mut p, mut out) = preview(mix);
        let mut aux = c.prepare(&dir.0).unwrap().unwrap();
        let previous = out.clone();
        p.process(&RAW, 6, 48000, &mut out, true, Some(&mut aux))
            .unwrap();
        assert_eq!(out, previous);
        aux.accepted(Drive::default(), 0, 1);
        aux.close(true);
        let s = done(&c);
        assert_eq!(s.preroll_saved, Some(false));
        assert_eq!(s.tracks.saved, 4);
        assert_eq!(fs::read(&private).unwrap(), b"existing");
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.0.join("Channels.json")).unwrap()).unwrap();
        assert_eq!(report["private_pre_roll"]["complete"], false);
        assert_eq!(report["private_pre_roll"]["expected_frames"], 1);
        dir.check("Dry channel 06", &[RAW[5]]);
    }

    #[test]
    fn malformed_or_changed_input_cannot_silently_reroute_the_programme() {
        let (mut c, mut p, mut out) = preview(MUSIC);
        assert!(
            c.select(Mix {
                route: ChannelRoute::Mono(6),
                ..MUSIC
            })
            .is_err()
        );
        assert!(
            c.select(Mix {
                route: ChannelRoute::Pair { left: 1, right: 1 },
                ..MUSIC
            })
            .is_err()
        );
        assert!(p.process(&RAW, 3, 48000, &mut out, false, None).is_err());
        assert!(p.process(&RAW, 6, 44100, &mut out, false, None).is_err());
        assert!(
            p.process(&RAW[..5], 6, 48000, &mut out, false, None)
                .is_err()
        );
        let mut raw = RAW;
        raw[5] = f32::NAN;
        p.process(&raw, 6, 48000, &mut out, false, None).unwrap();
        assert!(c.status().audience_error);
        assert!(out.iter().all(|s| s.is_finite()));
        raw[2] = f32::INFINITY;
        assert!(p.process(&raw, 6, 48000, &mut out, false, None).is_err());
    }

    #[test]
    fn raw_clipping_survives_a_quiet_blend_but_preview_faults_do_not_enter_the_take() {
        let (c, mut p, mut out) = preview(MUSIC);
        let mut raw = RAW;
        raw[3] = 1.;
        raw[5] = -1.;
        p.process(&raw, 6, 48000, &mut out, false, None).unwrap();
        assert!(out.iter().all(|v| v.abs() < 0.9));
        assert_eq!(c.status().raw_clips, [true, false, true]);
        c.reset_meters();
        p.process(&RAW, 6, 48000, &mut out, false, None).unwrap();
        assert_eq!(c.status().raw_clips, [false; 3]);
        raw[5] = f32::INFINITY;
        p.process(&raw, 6, 48000, &mut out, false, None).unwrap();
        let old = c.status();
        assert!(old.audience_error);
        assert_eq!(old.raw_clips, [true, false, false]);
        assert!(old.peaks.into_iter().all(f32::is_finite));
        p.process(&RAW, 6, 48000, &mut out, true, None).unwrap();
        let first = c.status();
        assert!(!first.audience_error);
        assert_eq!(first.raw_clips, [false; 3]);
        raw[3] = 0.;
        raw[2] = -1.;
        p.process(&raw, 6, 48000, &mut out, true, None).unwrap();
        c.reset_meters();
        p.process(&RAW, 6, 48000, &mut out, true, None).unwrap();
        assert!(c.status().audience_error);
        assert_eq!(c.status().raw_clips, [false, true, false]);
    }

    #[test]
    fn portable_device_discards_old_route_and_matches_raw_bus_on_same_clock() {
        let (mut input, mut source) = Input::synthetic(44100, 6, None).unwrap();
        let (mut c, mut p) = programme();
        let mut out = Vec::new();
        p.read_device(&mut input, &mut out, false, None).unwrap();
        source.push_f32(&RAW);
        p.read_device(&mut input, &mut out, false, None).unwrap();
        assert_eq!(&out, &RAW[..2]);
        source.push_f32(&[0.9; 6]);
        c.select(MUSIC).unwrap();
        p.read_device(&mut input, &mut out, false, None).unwrap();
        assert!(out.is_empty() && c.status().pending);
        source.push_f32(&RAW);
        assert!(p.read_device(&mut input, &mut out, false, None).unwrap());
        assert_eq!(out, preview(MUSIC).2);
        assert_eq!(c.status().rate, 44100);
        c.select(Mix {
            route: ChannelRoute::Mono(3),
            ..Mix::new(6).unwrap()
        })
        .unwrap();
        p.read_device(&mut input, &mut out, false, None).unwrap();
        source.push_f32(&RAW);
        p.read_device(&mut input, &mut out, false, None).unwrap();
        assert_eq!(out, [-0.5, -0.5]);
    }
}
