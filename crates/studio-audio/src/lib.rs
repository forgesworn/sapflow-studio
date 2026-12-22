//! A local soundcheck and recorder, independent of the UI and OBS session.
mod alerts;
mod backup;
pub use backup::BackupFolder;
mod buffer;
mod drive;
pub use alerts::{Alerts, Quiet, Report, Warning};
use buffer::DISK;
pub use buffer::{BackupStatus, WavProgress, WavQueue};
pub use drive::{
    Drive, DriveQualification, FolderCheck, SpeedClass, check_combined_space, check_folder,
    check_movie_space, combined_bytes_per_sec, qualify_drive, qualify_drive_sized,
    recording_seconds,
};
pub mod headphones;
mod input;
mod measurement;
mod opening;
pub use measurement::Measurements;
use opening::{Opening, Setup};
mod phase;
pub use phase::{MonoConfidence, PhaseConfidence};
mod preroll;
pub mod programme;
pub use preroll::PreRoll;
mod routing;
pub use routing::ChannelRoute;
mod soundcheck;
pub use soundcheck::{Signal, Soundcheck};
mod take;
mod tracks;
pub use input::{Input, devices};
use phase::PhaseMeter;
use preroll::{PreRollBuffer, TakeSpool};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
pub use take::{Format, WavWriter, pcm24, recover};
pub use tracks::{Audience, STEMS, StemName, TrackStatus, Tracks};

#[derive(Clone, PartialEq)]
pub enum Source {
    Device { id: cpal::DeviceId, name: String },
    Tone,
}

impl Source {
    pub fn label(&self) -> &str {
        match self {
            Self::Device { name, .. } => name,
            Self::Tone => "Test tone · no microphone",
        }
    }
}

/// Explicit configuration for opening a soundcheck session.
/// Pre-roll defaults to Off; routing defaults to the input's first channel or pair.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckOptions {
    pub route: Option<ChannelRoute>,
    pub preroll: PreRoll,
}

#[derive(Default, Clone)]
pub struct Status {
    pub supports_tracks: bool,
    pub tracks: Tracks,
    pub track_status: TrackStatus,
    pub track_peaks: [f32; STEMS + 1],
    pub audience_error: bool,
    pub measurements: Measurements,
    pub format: Option<Format>,
    pub input_channels: u16,
    pub route: Option<ChannelRoute>,
    pub preroll: PreRoll,
    pub preroll_frames: u64,
    pub phase: PhaseConfidence,
    pub peaks: [f32; 2],
    pub last_frame: Option<Instant>,
    pub last_clip: Option<Instant>,
    pub directory: Option<PathBuf>,
    pub frames: u64,
    pub part: u64,
    pub alerts: Alerts,
    pub drive: Drive,
    pub primary_failed: bool,
    pub backup: Option<BackupStatus>,
    pub cue_error: bool,
    pub error: Option<&'static str>,
    pub done: bool,
}

impl Status {
    pub fn milliseconds(&self) -> u64 {
        self.format
            .map_or(0, |f| self.frames * 1000 / u64::from(f.rate))
    }

    pub fn preroll_ms(&self) -> u64 {
        self.format
            .map_or(0, |f| self.preroll_frames * 1000 / u64::from(f.rate))
    }
}

enum Command {
    #[cfg(test)]
    HoldOpen(opening::Gate),
    #[cfg(test)]
    Pause(opening::Gate),
    #[cfg(test)]
    PauseAfterRead(opening::Gate),
    SetTracks(Tracks),
    Headphones(headphones::Feed),
    SetRoute(ChannelRoute),
    SetPreRoll(PreRoll),
    Record(
        PathBuf,
        Option<BackupFolder>,
        Tracks,
        PreRoll,
        Option<ChannelRoute>,
    ),
    Cue(String, String, Option<u64>),
    Stop,
}

pub struct Session {
    pub source: Source,
    shared: Arc<Mutex<Status>>,
    commands: mpsc::SyncSender<Command>,
    worker: std::thread::JoinHandle<()>,
    armed: bool,
    stopping: bool,
}

impl Session {
    pub fn check(source: Source) -> Self {
        Self::check_with_options(source, CheckOptions::default())
    }

    pub fn check_with_options(source: Source, options: CheckOptions) -> Self {
        let shared = Arc::new(Mutex::new(Status {
            preroll: options.preroll,
            ..Default::default()
        }));
        let (commands, rx) = mpsc::sync_channel(32);
        let status = shared.clone();
        let input = source.clone();
        let worker = std::thread::spawn(move || {
            let result = run(input, options, rx, &status);
            let mut s = status.lock().unwrap();
            s.error = result.err();
            s.done = true;
        });
        Self {
            source,
            shared,
            commands,
            worker,
            armed: false,
            stopping: false,
        }
    }

    #[cfg(test)]
    fn check_synthetic(input: Input, options: CheckOptions) -> Self {
        let shared = Arc::new(Mutex::new(Status {
            preroll: options.preroll,
            ..Default::default()
        }));
        let (commands, rx) = mpsc::sync_channel(32);
        let status = shared.clone();
        let worker = std::thread::spawn(move || {
            let result = run_input(input, true, options, rx, &status);
            let mut s = status.lock().unwrap();
            s.error = result.err();
            s.done = true;
        });
        Self {
            source: Source::Tone,
            shared,
            commands,
            worker,
            armed: false,
            stopping: false,
        }
    }

    pub fn status(&self) -> Status {
        let mut status = self.shared.lock().unwrap();
        if self.worker.is_finished() && !status.done {
            status.error = Some("The recording worker stopped unexpectedly.");
            status.done = true;
        }
        status.clone()
    }

    pub fn set_route(&mut self, route: ChannelRoute) -> Result<(), &'static str> {
        if self.armed || self.stopping {
            return Err("Stop recording before changing channel routing.");
        }
        let status = self.status();
        if status.done {
            return Err("The input is unavailable.");
        }
        if status.format.is_none() || status.input_channels == 0 {
            return Err("Wait for the input to be ready.");
        }
        route.validate(status.input_channels)?;
        self.commands
            .try_send(Command::SetRoute(route))
            .map_err(|_| "The input is unavailable.")?;
        Ok(())
    }

    pub fn set_preroll(&mut self, preroll: PreRoll) -> Result<(), &'static str> {
        if self.armed || self.stopping {
            return Err("Cannot change pre-roll while recording.");
        }
        let status = self.status();
        if status.done {
            return Err("The input is unavailable.");
        }
        if status.tracks.active() && preroll.enabled() {
            return Err("Turn off dry tracks and the audience microphone before using pre-roll.");
        }
        self.commands
            .try_send(Command::SetPreRoll(preroll))
            .map_err(|_| "The input is unavailable.")?;
        Ok(())
    }

    /// Changing the mix clears pre-roll and stops any headphone monitor.
    pub fn set_tracks(&mut self, tracks: Tracks) -> Result<(), &'static str> {
        let status = self.status();
        if self.stopping || self.armed || status.done || !status.supports_tracks {
            return Err("Check levels on a mixer before choosing extra channels.");
        }
        let route = status.route.ok_or("Wait for the input to be ready.")?;
        tracks.validate(route, status.input_channels)?;
        self.commands
            .try_send(Command::SetTracks(tracks))
            .map_err(|_| "The input is unavailable.")
    }

    pub fn record(&mut self, parent: PathBuf) -> Result<(), &'static str> {
        self.record_with_backup(parent, None)
    }

    pub fn record_with_backup(
        &mut self,
        parent: PathBuf,
        backup: Option<BackupFolder>,
    ) -> Result<(), &'static str> {
        let status = self.status();
        if self.armed || self.stopping || status.format.is_none() || status.done {
            return Err("Wait for the input to be ready.");
        }
        if let Some(folder) = &backup {
            folder.check(&parent)?;
        }
        self.commands
            .try_send(Command::Record(
                parent,
                backup,
                status.tracks,
                status.preroll,
                status.route,
            ))
            .map_err(|_| "The input is unavailable.")?;
        self.armed = true;
        Ok(())
    }

    pub fn armed(&self) -> bool {
        self.armed
    }

    pub fn stopping(&self) -> bool {
        self.stopping
    }

    pub fn cue(&self, title: &str, scene: &str, obs_ms: Option<u64>) -> Result<(), &'static str> {
        if !self.armed || self.stopping || title.len() > 512 || scene.len() > 512 {
            return Err("No active take for this cue.");
        }
        self.commands
            .try_send(Command::Cue(title.into(), scene.into(), obs_ms))
            .map_err(|_| "The recorder could not accept this cue. Keep the desk log.")
    }

    pub fn stop(&mut self) -> Result<(), &'static str> {
        if !self.stopping {
            self.commands
                .try_send(Command::Stop)
                .map_err(|_| "Recorder busy. Try Stop again.")?;
            self.stopping = true;
        }
        Ok(())
    }
}

struct ActiveTake {
    opening_frames: u64,
    queue: WavQueue,
    progress: WavProgress,
    spool: TakeSpool,
    writers: tracks::Writers,
}

fn effective_drive(progress: &WavProgress, queued_frames: u64, format: Format) -> Drive {
    let mut drive = progress.drive();
    if !progress.failed() && queued_frames > 0 {
        drive.pending_ms = drive
            .pending_ms
            .saturating_add(queued_frames * 1000 / u64::from(format.rate));
    }
    drive
}

fn update_progress_status(
    status: &mut Status,
    progress: &WavProgress,
    queued_frames: u64,
    format: Format,
) {
    status.frames = progress.frames();
    status.part =
        status.frames.saturating_sub(1) / (u64::from(format.rate) * take::PART_SECONDS) + 1;
    status.alerts = progress.alerts();
    status.measurements = progress.measurements();
    status.drive = effective_drive(progress, queued_frames, format);
    status.primary_failed = progress.failed();
    status.backup = progress.backup();
}

fn run(
    source: Source,
    options: CheckOptions,
    rx: mpsc::Receiver<Command>,
    shared: &Mutex<Status>,
) -> Result<(), &'static str> {
    let tone = source == Source::Tone;
    let input = input::Input::open_with_route(source, options.route)?;
    run_input(input, tone, options, rx, shared)
}

fn run_input(
    mut input: Input,
    tone: bool,
    options: CheckOptions,
    rx: mpsc::Receiver<Command>,
    shared: &Mutex<Status>,
) -> Result<(), &'static str> {
    let input_channels = input.input_channels();
    let mut format = input.format;
    let mut route = input.route();
    let mut tracks = Tracks::default();
    let mut audience_error = false;
    let mut track_peaks = [0f32; STEMS + 1];
    let mut preroll_buf = PreRollBuffer::new(format, options.preroll);
    let mut committed_preroll_frames = 0u64;
    let mut phase_meter = PhaseMeter::default();
    let mut headphones: Option<headphones::Feed> = None;
    let mut take: Option<ActiveTake> = None;
    let mut opening: Option<Opening> = None;
    #[cfg(test)]
    let mut gate = None;
    let mut last = Instant::now();
    let mut samples = Vec::new();
    let mut peaks = [0f32; 2];
    let mut interrupted = false;
    let mut result = loop {
        let cmd = rx.recv_timeout(Duration::from_millis(12));
        if opening.as_ref().is_some_and(Opening::ready)
            && let Err(e) = opening.take().unwrap().activate(&mut take, shared)
        {
            break Err(e);
        }
        let recording = take.is_some() || opening.is_some();
        let read = if recording {
            input.read_recorder(&mut samples)
        } else {
            input.read(&mut samples)
        };
        if let Err(error) = read {
            // Never play an interrupted tail or advance a preview. Keep
            // complete, selected frames on the already armed take only.
            interrupted = recording;
            break Err(error);
        }
        if samples.is_empty() {
            if let Some(active) = &mut take {
                if let Err(e) = active
                    .spool
                    .flush(&mut active.queue, &active.progress, false)
                {
                    let mut s = shared.lock().unwrap();
                    s.drive =
                        effective_drive(&active.progress, active.spool.queued_frames(), format);
                    break Err(e);
                }
                let mut s = shared.lock().unwrap();
                update_progress_status(
                    &mut s,
                    &active.progress,
                    active.spool.queued_frames(),
                    format,
                );
            }
            if last.elapsed() > Duration::from_secs(4) {
                break Err("No audio frames. Check microphone access and the selected input.");
            }
        } else {
            last = Instant::now();
            if tracks.active() {
                audience_error |= tracks.blend(format, &mut samples, &input.extra);
                for peak in &mut track_peaks {
                    *peak *= 0.94;
                }
                for frame in &input.extra {
                    for (peak, x) in track_peaks.iter_mut().zip(frame) {
                        if x.is_finite() {
                            *peak = peak.max(x.abs());
                        }
                    }
                }
            }
            for p in &mut peaks {
                *p *= 0.94;
            }
            for (i, v) in samples.iter().enumerate() {
                let channel = i % usize::from(format.channels);
                peaks[channel] = peaks[channel].max(v.abs());
            }
            if format.channels == 1 {
                peaks[1] = 0.0;
            }
            let phase = phase_meter.observe(format, &samples);
            if let Some(feed) = &mut headphones {
                feed.push_buffered(format, route, &samples, &input.timing);
            }
            if let Some(active) = &mut take {
                if let Err(e) = active.push(samples.clone(), &input.extra) {
                    let mut s = shared.lock().unwrap();
                    s.drive =
                        effective_drive(&active.progress, active.spool.queued_frames(), format);
                    break Err(e);
                }
            } else if let Some(pending) = &mut opening {
                if let Err(e) = pending.stage(&samples, &input.extra) {
                    break Err(e);
                }
            } else {
                preroll_buf.push(&samples);
            }
            let mut s = shared.lock().unwrap();
            s.format = Some(format);
            s.input_channels = input_channels;
            s.route = Some(route);
            s.supports_tracks = input.supports_tracks();
            s.track_peaks = track_peaks;
            s.audience_error = audience_error;
            s.preroll = preroll_buf.preroll();
            s.preroll_frames = if recording {
                committed_preroll_frames
            } else {
                preroll_buf.frames()
            };
            s.phase = phase;
            s.peaks = peaks;
            s.last_frame = Some(last);
            if peaks[..usize::from(format.channels)]
                .iter()
                .any(|&p| p >= 1.)
            {
                s.last_clip = Some(last);
            }
            if let Some(active) = &take {
                s.track_status.failed = active.writers.failed();
                update_progress_status(
                    &mut s,
                    &active.progress,
                    active.spool.queued_frames(),
                    format,
                );
            }
        }
        match cmd {
            #[cfg(test)]
            Ok(Command::HoldOpen(wait)) => gate = Some(wait),
            #[cfg(test)]
            Ok(Command::PauseAfterRead(wait)) => input.after_read = Some(wait),
            #[cfg(test)]
            Ok(Command::Pause(pause)) => {
                if let Err(e) = pause.wait() {
                    break Err(e);
                }
            }
            Ok(Command::Headphones(feed)) => headphones = Some(feed),
            Ok(Command::SetTracks(next)) => {
                if !recording && next != tracks {
                    input.set_tracks(next)?;
                    tracks = next;
                    preroll_buf.set_preroll(PreRoll::Off);
                    phase_meter.reset();
                    headphones = None;
                    peaks = [0.; 2];
                    track_peaks.fill(0.);
                    audience_error = false;
                    let mut s = shared.lock().unwrap();
                    s.tracks = tracks;
                    s.track_peaks = track_peaks;
                    s.audience_error = false;
                    s.phase = PhaseConfidence::default();
                    s.peaks = peaks;
                    s.last_clip = None;
                    s.preroll = PreRoll::Off;
                    s.preroll_frames = 0;
                }
            }
            Ok(Command::SetRoute(new_route)) => {
                if !recording && input.set_route(new_route) == Ok(true) {
                    format = input.format;
                    route = input.route();
                    tracks = Tracks::default();
                    audience_error = false;
                    track_peaks.fill(0.);
                    preroll_buf.reconfigure(format);
                    phase_meter.reset();
                    headphones = None;
                    peaks = [0f32; 2];
                    last = Instant::now();
                    let mut s = shared.lock().unwrap();
                    if s.format.is_some() {
                        s.format = Some(format);
                    }
                    s.input_channels = input_channels;
                    s.route = Some(route);
                    s.tracks = tracks;
                    s.track_peaks = track_peaks;
                    s.audience_error = false;
                    s.preroll_frames = 0;
                    s.phase = PhaseConfidence::default();
                    s.peaks = peaks;
                    s.last_clip = None;
                }
            }
            Ok(Command::SetPreRoll(new_preroll)) => {
                if !recording && !tracks.active() {
                    preroll_buf.set_preroll(new_preroll);
                    let mut s = shared.lock().unwrap();
                    s.preroll = preroll_buf.preroll();
                    s.preroll_frames = preroll_buf.frames();
                }
            }
            Ok(Command::Record(parent, folder, expected, lead, selected)) => {
                if tracks != expected
                    || Some(route) != selected
                    || preroll_buf.preroll() != lead
                    || (tracks.active() && lead.enabled())
                {
                    break Err(
                        "Channel settings changed. Check the input and try recording again.",
                    );
                }
                committed_preroll_frames = preroll_buf.frames();
                let fresh = PreRollBuffer::new(format, preroll_buf.preroll());
                opening = Some(Opening::start(Setup {
                    parent,
                    backup: folder,
                    format,
                    input_channels,
                    route,
                    tone,
                    tracks,
                    preview: std::mem::replace(&mut preroll_buf, fresh),
                    #[cfg(test)]
                    gate: gate.take(),
                })?);
                audience_error = false;
                let mut s = shared.lock().unwrap();
                s.audience_error = false;
                s.preroll_frames = committed_preroll_frames;
            }
            Ok(Command::Cue(title, scene, obs_ms)) => {
                if let Some(active) = &mut take {
                    if let Err(e) = active.cue(title, scene, obs_ms) {
                        let mut s = shared.lock().unwrap();
                        s.drive =
                            effective_drive(&active.progress, active.spool.queued_frames(), format);
                        break Err(e);
                    }
                } else if let Some(pending) = &mut opening
                    && let Err(e) = pending.cue(title, scene, obs_ms)
                {
                    break Err(e);
                }
            }
            Ok(Command::Stop) => break Ok(()),
            Err(mpsc::RecvTimeoutError::Disconnected) => break Err("Capture closed."),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    drop(headphones);
    if let Err(e) = result {
        shared.lock().unwrap().error = Some(e);
    }
    let tail = if interrupted {
        input.interrupted_tail(samples)
    } else {
        drop(input);
        Vec::new()
    };
    if let Some(pending) = opening
        && let Err(e) = pending.activate(&mut take, shared)
    {
        result = Err(e);
    }
    if let Some(mut active) = take {
        // The input is closed. Append the final selected snapshots after
        // opening, outside its two-second live deadline. Never let a dry
        // writer delay the main or backup WAV on this path.
        let mut dry_tail = Vec::new();
        for mut batch in tail {
            audience_error |= tracks.blend(format, &mut batch.samples, &batch.extra);
            if active.push_master(batch.samples).is_err() {
                break;
            }
            if !batch.extra.is_empty() {
                dry_tail.push(batch.extra);
            }
        }
        if dry_tail.is_empty() {
            if result.is_err()
                && let Some(reason) = active.queue.dry_stop_after(active.opening_frames)
            {
                active.writers.stop(reason);
            } else if interrupted {
                active.writers.stop("input_interrupted");
            } else {
                active.writers.close(result.is_ok());
            }
        }
        if let Err(e) = active
            .spool
            .drain_on_stop(&mut active.queue, &active.progress, |queued| {
                let mut s = shared.lock().unwrap();
                update_progress_status(&mut s, &active.progress, queued, format);
            })
            && result.is_ok()
        {
            result = Err(e);
        }
        active.queue.close(result.is_ok());
        while !active.progress.finished() {
            {
                let mut s = shared.lock().unwrap();
                s.frames = active.progress.frames();
                s.backup = active.progress.backup();
                s.primary_failed = active.progress.failed();
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let backup = active.progress.backup();
        let alerts = active.progress.alerts();
        let measurements = active.progress.measurements();
        let tail_stop = active.progress.drive().dry_stop_reason();
        let (saved, _, cue_error) = active.progress.wait();
        if !dry_tail.is_empty() {
            if let Some(reason) = tail_stop {
                active.writers.stop(reason);
            } else if saved.is_err() {
                active.writers.stop("master_failed");
            } else {
                for extra in dry_tail {
                    active.writers.append_interrupted_tail(&extra);
                }
            }
            active.writers.stop("input_interrupted");
        }
        let track_status = active.writers.finish(audience_error);
        let mut s = shared.lock().unwrap();
        s.track_status = track_status;
        s.audience_error = audience_error;
        s.backup = backup;
        s.primary_failed = saved.is_err();
        s.alerts = alerts;
        s.measurements = measurements;
        s.cue_error = cue_error;
        s.drive = Drive::default();
        if let Some(b) = &s.backup
            && b.saved()
            && s.primary_failed
        {
            s.frames = b.frames;
        } else {
            s.frames = saved?;
        }
        s.part = s.frames.saturating_sub(1) / (u64::from(format.rate) * take::PART_SECONDS) + 1;
        if s.frames == 0 && result.is_ok() {
            return Err("No audio was captured.");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn wait_until(session: &Session, ready: impl Fn(&Status) -> bool) -> Status {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let s = session.status();
            if ready(&s) {
                return s;
            }
            assert!(Instant::now() < deadline && !s.done, "{:?}", s.error);
            std::thread::sleep(Duration::from_millis(12));
        }
    }

    #[test]
    fn multichannel_session_routes_arbitrary_pair_clears_preroll_and_tracks_phase() {
        let (input, mut source) = Input::synthetic(8000, 8, None).unwrap();
        let running = Arc::new(AtomicBool::new(true));
        let prod_running = running.clone();
        let producer = std::thread::spawn(move || {
            // Ch 7 & 8 carry a changing signal with opposite polarity.
            let frame = [0.1f32, 0.2, 0.3, 0.3, 0.4, 0.0, 0.5, -0.5];
            let block = [frame, frame.map(|v| -v)].concat().repeat(80);
            while prod_running.load(Ordering::Relaxed) {
                source.push_f32(&block);
                std::thread::sleep(Duration::from_millis(10));
            }
        });

        let mut session = Session::check_synthetic(
            input,
            CheckOptions {
                route: None,
                preroll: PreRoll::Seconds15,
            },
        );
        let initial = wait_until(&session, |s| s.preroll_frames >= 4000);
        assert_eq!(initial.input_channels, 8);
        assert_eq!(initial.route, Some(ChannelRoute::pair(1, 2).unwrap()));
        assert!(
            session
                .set_route(ChannelRoute::pair(1, 9).unwrap())
                .is_err()
        );

        // Switch to arbitrary pair Ch 7 & 8: old Ch 1 & 2 pre-roll must be discarded.
        session
            .set_route(ChannelRoute::pair(7, 8).unwrap())
            .unwrap();
        let routed = wait_until(&session, |s| {
            s.route == Some(ChannelRoute::pair(7, 8).unwrap())
                && s.preroll_frames >= 8000
                && s.phase.confidence == MonoConfidence::Cancelling
        });
        assert_eq!(routed.input_channels, 8);
        assert!(routed.phase.correlation.unwrap() < -0.95);

        session.record(std::env::temp_dir()).unwrap();
        assert!(
            session
                .set_route(ChannelRoute::pair(1, 2).unwrap())
                .is_err()
        );
        assert!(session.set_preroll(PreRoll::Off).is_err());

        wait_until(&session, |s| {
            s.directory.is_some() && s.frames >= s.preroll_frames + 800
        });
        session.cue("Chorus", "Stage", Some(900)).unwrap();
        wait_until(&session, |s| {
            s.directory.is_some() && s.frames >= s.preroll_frames + 1600
        });
        session.stop().unwrap();
        let end = wait_until(&session, |s| s.done);
        running.store(false, Ordering::Relaxed);
        producer.join().unwrap();

        assert_eq!(end.error, None);
        assert!(end.preroll_frames >= 8000);
        assert!(end.frames > end.preroll_frames);
        let dir = end.directory.unwrap();
        let wav = std::fs::read(dir.join("Audio-001.wav")).unwrap();
        let log: Vec<serde_json::Value> = std::fs::read_to_string(dir.join("Cues.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        std::fs::remove_dir_all(dir).unwrap();

        // Every stereo cycle, including pre-roll, must be from Ch 7 & 8.
        assert_eq!(wav.len(), 60 + end.frames as usize * 6);
        let mut expected = Vec::new();
        pcm24(&[0.5, -0.5, -0.5, 0.5], &mut expected);
        assert!(
            wav[60..]
                .iter()
                .eq(expected.iter().cycle().take(wav.len() - 60))
        );
        assert_eq!(log.len(), 3);
        assert_eq!(log[0]["input_channels"], 8);
        assert_eq!(log[0]["route"], serde_json::json!([7, 8]));
        assert_eq!(log[0]["preroll_seconds"], 15);
        assert_eq!(log[0]["preroll_frames"], end.preroll_frames);
        assert!(log[1]["frame"].as_u64().unwrap() >= end.preroll_frames);
        assert_eq!(log[1]["title"], "Chorus");
        assert_eq!(log[2]["event"], "stop");
    }

    #[test]
    fn tone_session_defaults_preroll_off_and_prepends_when_opted_in() {
        let mut session = Session::check(Source::Tone);
        let ready = wait_until(&session, |s| {
            s.format.is_some() && s.phase.confidence == MonoConfidence::Moderate
        });
        assert_eq!(ready.preroll, PreRoll::Off);
        assert_eq!(ready.preroll_frames, 0);
        assert_eq!(ready.route, Some(ChannelRoute::pair(1, 2).unwrap()));

        // Verify enabling and disabling pre-roll discards buffered audio immediately.
        session.set_preroll(PreRoll::Seconds30).unwrap();
        wait_until(&session, |s| {
            s.preroll == PreRoll::Seconds30 && s.preroll_frames > 0
        });
        session.set_preroll(PreRoll::Off).unwrap();
        wait_until(&session, |s| {
            s.preroll == PreRoll::Off && s.preroll_frames == 0
        });

        // Opt in to 15 s pre-roll, swap L/R, let selected audio buffer, then record.
        session
            .set_route(ChannelRoute::pair(2, 1).unwrap())
            .unwrap();
        session.set_preroll(PreRoll::Seconds15).unwrap();
        let buffered = wait_until(&session, |s| {
            s.route == Some(ChannelRoute::pair(2, 1).unwrap()) && s.preroll_frames >= 12_000
        });
        assert_eq!(buffered.preroll, PreRoll::Seconds15);

        session.record(std::env::temp_dir()).unwrap();
        wait_until(&session, |s| {
            s.directory.is_some() && s.frames >= s.preroll_frames + 4800
        });
        session.cue("Downbeat", "Main", None).unwrap();
        session.stop().unwrap();
        let end = wait_until(&session, |s| s.done);
        assert_eq!(end.error, None);
        assert!(end.preroll_frames >= 12_000);
        assert!(end.frames > end.preroll_frames);

        let dir = end.directory.unwrap();
        let wav = std::fs::read(dir.join("Audio-001.wav")).unwrap();
        let log: Vec<serde_json::Value> = std::fs::read_to_string(dir.join("Cues.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        std::fs::remove_dir_all(dir).unwrap();

        // First 4800 frames (100 ms of pre-roll) must reflect swapped Ch 2 (0.125) / Ch 1 (0.25).
        let sample = |bytes: &[u8]| -> f32 {
            let sign = if bytes[2] & 0x80 != 0 { 0xff } else { 0x00 };
            i32::from_le_bytes([bytes[0], bytes[1], bytes[2], sign]) as f32 / 8388608.0
        };
        let mut left_peak = 0.0f32;
        let mut right_peak = 0.0f32;
        for frame in wav[60..60 + 4800 * 6].chunks_exact(6) {
            left_peak = left_peak.max(sample(&frame[..3]).abs());
            right_peak = right_peak.max(sample(&frame[3..]).abs());
        }
        assert!(left_peak > 0.11 && left_peak < 0.14, "{left_peak}");
        assert!(right_peak > 0.23 && right_peak < 0.27, "{right_peak}");
        assert_eq!(log[0]["route"], serde_json::json!([2, 1]));
        assert_eq!(log[0]["preroll_seconds"], 15);
        assert_eq!(log[1]["title"], "Downbeat");
        assert!(log[1]["frame"].as_u64().unwrap() >= end.preroll_frames);
    }
}
