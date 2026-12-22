//! Local video capture and stream ingest on Linux and Windows.
mod codecs;
#[cfg(target_os = "linux")]
#[path = "portable/hw_linux.rs"]
mod hw_backend;
#[cfg(windows)]
#[path = "portable/hw_windows.rs"]
mod hw_backend;
pub(crate) mod mkv;
#[cfg(target_os = "linux")]
#[path = "portable/linux.rs"]
mod native;
#[cfg(windows)]
#[path = "portable/windows.rs"]
mod native;
mod output;
mod picture;
mod stream;

use crate::{
    CameraSwitch, Input, MasterStatus, PREVIEW_BYTES, PixelFormat, RecordConfig, Stream,
    StreamStatus, Take, VideoProfile, convert,
};
use output::Output;
use picture::{CameraFeed, Pattern};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use studio_audio::{
    Format, Source, WavProgress, WavQueue,
    programme::{Control, Extras, Mixer},
};

const MAX_VIDEO_FRAME: usize = 40 * 1024 * 1024;
const DISK: &str = "WAV interrupted. Check the disk and recover the last part.";
const SOUND: &str = "Sound interrupted. Check the mixer and the end of the take.";
const WAIT: &str = "Wait for the selected inputs before recording.";

#[derive(Clone)]
pub struct Device {
    pub name: String,
    pub audio: bool,
    id: String,
    source: Option<Source>,
}

impl Device {
    fn camera(name: String, id: String) -> Self {
        Self {
            name,
            id,
            audio: false,
            source: None,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

pub(crate) fn recover_impl(source: &Path, destination: &Path) -> Result<u64, &'static str> {
    crate::recover_portable::recover(source, destination)
}

/// Export complete fragments/clusters without re-encoding. Call on a worker thread.
pub fn recover(source: &Path, destination: &Path) -> Result<u64, &'static str> {
    recover_impl(source, destination)
}

pub fn devices() -> Vec<Device> {
    let mut devices = native::devices();
    if !devices.is_empty() {
        devices.extend(studio_audio::devices().into_iter().map(|source| Device {
            name: source.label().to_owned(),
            audio: true,
            id: format!("audio:{}", source.label()),
            source: Some(source),
        }));
    }
    devices
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Status {
    pub preview: i64,
    pub frames: i64,
    pub milliseconds: i64,
    master_frame: u64,
    pub dropped: i64,
    pub movie_skipped: u64,
    pub stream_skipped: u64,
    camera_absent: u8,
    pub camera_losses: u64,
    pub holding_frames: u64,
    pub peak: i64,
    pub peak_right: i64,
    pub clips: i64,
    pub soundcheck: studio_audio::Soundcheck,
    pub format: Option<Format>,
    pub video_bytes: u64,
    movie_error: Option<&'static str>,
    pub video_error: Option<&'static str>,
    pub audio_buffers: u64,
    error: Option<&'static str>,
    hardware: bool,
    recording: bool,
    done: bool,
}

impl Status {
    pub fn audio_format(self) -> Option<Format> {
        self.format
    }
    pub fn hardware(self) -> bool {
        self.hardware
    }
    fn clear_levels(&mut self) {
        self.soundcheck = Default::default();
        self.peak = 0;
        self.peak_right = 0;
        self.clips = 0;
    }

    pub fn active(self) -> bool {
        self.recording && !self.done
    }
    pub fn finished(self) -> bool {
        self.done
    }
    pub fn has_audio(self) -> bool {
        self.format.is_some()
    }
    pub fn camera_absent(self) -> bool {
        self.camera_absent == 1
    }
    pub fn camera_switching(self) -> bool {
        self.camera_absent == 2
    }
    pub fn camera_notice(self) -> Option<&'static str> {
        if self.error.is_some() || self.video_error.is_some() {
            return None;
        }
        if self.finished() {
            (self.camera_losses > 0).then_some(
                "Camera dropped out during the take. Holding picture covered the gap while sound continued.",
            )
        } else if self.camera_switching() {
            Some("Switching camera. Holding picture active while sound continues.")
        } else if self.camera_absent() {
            Some("Camera signal lost. Holding picture active while sound continues.")
        } else {
            None
        }
    }
    pub fn movie_error(self) -> Option<&'static str> {
        self.movie_error
    }
    pub fn error(self) -> Option<&'static str> {
        self.error
    }
    pub fn stream_issue(self) -> Option<&'static str> {
        self.format
            .and_then(|f| studio_stream::AacRate::from_hz(f.rate).err())
    }
    pub fn ready(self) -> bool {
        self.preview > 0 && (!self.has_audio() || self.audio_buffers > 0) && !self.done
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Frame {
    data: Arc<[u8]>,
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
    missed: u32,
}

struct Snapshot {
    status: Status,
    card: Option<Arc<[u8]>>,
    title: Option<Arc<Mutex<crate::lower_third::render::ActiveTitle>>>,
    pixels: Vec<u8>,
    active_camera: Option<String>,
    switch_state: CameraSwitch,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            status: Status::default(),
            card: None,
            title: None,
            pixels: Vec::new(),
            active_camera: None,
            switch_state: CameraSwitch::Idle,
        }
    }
}
type Shared = Arc<Mutex<Snapshot>>;

struct Recording {
    archive_dir: std::path::PathBuf,
    mirror_dir: Option<std::path::PathBuf>,
    format: Option<Format>,
    config: RecordConfig,
    wav: Option<WavQueue>,
    extras: Option<Extras>,
    clock: Option<crate::clock::ClockTracker>,
    rehearsal: bool,
    simulate_movie_failure: bool,
    stream: Option<stream::Feed>,
}

enum Command {
    Start(Box<Recording>),
    SwitchCamera { id: String, name: String },
    Stop,
}

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

pub struct Session {
    id: u64,
    pub(crate) pattern: bool,
    pub(crate) mix: Control,
    profile: VideoProfile,
    take: Option<Take>,
    shared: Shared,
    commands: mpsc::Sender<Command>,
    worker: thread::JoinHandle<()>,
    stopping: bool,
    monitor: Option<stream::Monitor>,
    master: Option<WavProgress>,
    clock: Option<crate::clock::ClockObserver>,
    active_camera: Option<String>,
}

impl Session {
    pub fn open(input: Input<'_>) -> Result<Self, &'static str> {
        Self::open_with_profile(input, VideoProfile::default())
    }
    fn open_with_profile_and_opener<F>(
        input: Input<'_>,
        profile: VideoProfile,
        opener: F,
    ) -> Result<Self, &'static str>
    where
        F: FnMut(&str, VideoProfile) -> CameraFeed + Send + 'static,
    {
        profile.validate()?;
        let (id, source) = match input {
            Input::Pattern { tone } => (None, tone.then_some(Source::Tone)),
            Input::Camera { camera, microphone } => {
                if camera.audio || microphone.is_some_and(|d| !d.audio) {
                    return Err("Check the input types.");
                }
                (
                    Some(camera.id.clone()),
                    microphone.and_then(|d| d.source.clone()),
                )
            }
        };
        let initial_camera = id.clone();
        let mut open_fn = opener;
        Ok(Self::launch(
            id.map(|cam_id| open_fn(&cam_id, profile)),
            initial_camera,
            source,
            profile,
            open_fn,
        ))
    }
    pub fn open_with_profile(
        input: Input<'_>,
        profile: VideoProfile,
    ) -> Result<Self, &'static str> {
        Self::open_with_profile_and_opener(input, profile, |cam_id, prof| {
            CameraFeed::open(cam_id.to_owned(), prof)
        })
    }
    pub const fn profile(&self) -> VideoProfile {
        self.profile
    }
    pub fn id(&self) -> u64 {
        self.id
    }
    fn launch<F>(
        camera: Option<CameraFeed>,
        initial_camera: Option<String>,
        source: Option<Source>,
        profile: VideoProfile,
        opener: F,
    ) -> Self
    where
        F: FnMut(&str, VideoProfile) -> CameraFeed + Send + 'static,
    {
        let pattern = camera.is_none();
        let shared = Arc::new(Mutex::new(Snapshot {
            active_camera: initial_camera.clone(),
            ..Snapshot::default()
        }));
        let state = shared.clone();
        let (commands, rx) = mpsc::channel();
        let (mix, processor) = studio_audio::programme::programme();
        let cam_id = initial_camera.clone();
        let worker = thread::spawn(move || {
            let result = run_with_opener(
                (camera, cam_id),
                source,
                profile,
                rx,
                &state,
                processor,
                opener,
            );
            let mut state = state.lock().unwrap();
            state.status.error = result
                .err()
                .or(state.status.video_error)
                .or(state.status.movie_error);
            state.status.done = true;
        });
        Self {
            id: NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
            pattern,
            mix,
            profile,
            take: None,
            shared,
            commands,
            worker,
            stopping: false,
            monitor: None,
            master: None,
            clock: None,
            active_camera: initial_camera,
        }
    }

    pub fn active_camera_id(&mut self) -> Option<&str> {
        let current = { self.snapshot().active_camera.clone() };
        self.active_camera = current;
        self.active_camera.as_deref()
    }

    pub fn camera_switch(&mut self) -> CameraSwitch {
        let (current, switch_state) = {
            let state = self.snapshot();
            (state.active_camera.clone(), state.switch_state.clone())
        };
        self.active_camera = current;
        switch_state
    }

    pub fn switch_camera(&mut self, camera: &Device) -> Result<(), &'static str> {
        if camera.audio {
            return Err("Choose a camera, not an audio input.");
        }
        if self.pattern {
            return Err("Camera switching is unavailable on the test pattern.");
        }
        if self.stopping {
            return Err("Cannot switch camera while stopping.");
        }
        let s = self.status();
        if s.finished() || s.error().is_some() {
            return Err("The camera session is no longer active.");
        }
        if !s.has_audio() {
            return Err("Live camera switching requires an active audio input.");
        }
        if s.preview == 0 {
            return Err("Wait for a picture before switching cameras.");
        }
        {
            let mut state = self.snapshot();
            if state.switch_state.is_switching() {
                return Err("A camera switch is already in progress.");
            }
            if state.active_camera.as_deref() == Some(camera.id()) {
                return Err("That camera is already live.");
            }
            state.switch_state = CameraSwitch::Switching {
                target: Some(camera.name.clone()),
            };
        }
        self.commands
            .send(Command::SwitchCamera {
                id: camera.id.clone(),
                name: camera.name.clone(),
            })
            .map_err(|_| "The camera session is no longer active.")
    }

    pub(crate) fn select_card(&self, card: Option<&crate::SceneCard>) -> Result<(), &'static str> {
        let encoded_card = match card {
            Some(card) => {
                let target = self.profile;
                let same_dims = card.dimensions() == target.dimensions();
                if target.pixel_format == PixelFormat::Mjpeg && same_dims {
                    Some(card.jpeg.clone())
                } else {
                    let scaled = (!same_dims).then(|| {
                        convert::scale_rgb24(
                            &card.data,
                            card.width,
                            card.height,
                            target.width,
                            target.height,
                        )
                    });
                    let rgb: &[u8] = scaled.as_deref().unwrap_or(&card.data);
                    let bytes = match target.pixel_format {
                        PixelFormat::Mjpeg => {
                            let mut jpeg = Vec::new();
                            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
                                .encode(
                                    rgb,
                                    target.width,
                                    target.height,
                                    image::ExtendedColorType::Rgb8,
                                )
                                .map_err(|_| "Cannot prepare this programme card.")?;
                            jpeg
                        }
                        PixelFormat::Bgra => convert::rgb24_to_bgra(rgb),
                        PixelFormat::Nv12 => {
                            convert::rgb24_to_nv12(rgb, target.width, target.height, target.colour)
                        }
                        PixelFormat::P010 => {
                            convert::rgb24_to_p010(rgb, target.width, target.height, target.colour)
                        }
                        PixelFormat::Yuyv => {
                            convert::rgb24_to_yuyv(rgb, target.width, target.height, target.colour)
                        }
                        PixelFormat::Uyvy => {
                            convert::rgb24_to_uyvy(rgb, target.width, target.height, target.colour)
                        }
                    };
                    Some(Arc::from(bytes))
                }
            }
            None => None,
        };
        let mut state = self.snapshot();
        if !state.status.active() || state.status.video_error.is_some() {
            return Err("Could not change the picture. Check the take and try again.");
        }
        if encoded_card.is_some()
            && let Some(old) = state.title.take()
        {
            old.lock().unwrap().end();
        }
        state.card = encoded_card;
        Ok(())
    }

    /// Queue a programme title on the current movie. Empty lines clear it.
    pub fn set_lower_third(&self, title: &str, detail: &str) -> Result<(), &'static str> {
        if let Some(parsed) = crate::lower_third::LowerThird::parse(title, detail)? {
            self.queue_lower_third(&parsed, false)?;
        } else {
            let mut state = self.snapshot();
            if !state.status.active() || state.status.video_error.is_some() {
                return Err("Could not queue the title.");
            }
            if let Some(old) = state.title.take() {
                old.lock().unwrap().end();
            }
        }
        Ok(())
    }

    /// Queue a non-empty programme title and monitor its local compositing status.
    /// A fade, when requested, lasts 200 ms of picture time. Clearing is immediate.
    pub fn show_lower_third(
        &self,
        title: &str,
        detail: &str,
        fade_in: bool,
    ) -> Result<crate::lower_third::TitleTally, &'static str> {
        let parsed = crate::lower_third::LowerThird::new(title, Some(detail))?;
        self.queue_lower_third(&parsed, fade_in)
    }

    fn queue_lower_third(
        &self,
        parsed: &crate::lower_third::LowerThird,
        fade_in: bool,
    ) -> Result<crate::lower_third::TitleTally, &'static str> {
        let patch = crate::lower_third::render::OverlayPatch::rasterise(
            parsed,
            self.profile.width,
            self.profile.height,
        )
        .ok_or("Could not queue the title.")?;
        let mut state = self.snapshot();
        if !state.status.active() || state.status.video_error.is_some() {
            return Err("Could not queue the title.");
        }
        if let Some(old) = state.title.take() {
            old.lock().unwrap().end();
        }
        let (tally, word) = crate::lower_third::TitleTally::new_portable();
        state.title = Some(Arc::new(Mutex::new(
            crate::lower_third::render::ActiveTitle::new(patch, fade_in, word),
        )));
        Ok(tally)
    }

    fn snapshot(&self) -> std::sync::MutexGuard<'_, Snapshot> {
        let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if self.worker.is_finished() && !state.status.done {
            state.status.done = true;
            state.status.error = Some("Recording worker interrupted. Check both files.");
        }
        state
    }
    pub fn alerts(&self) -> studio_audio::Alerts {
        self.master
            .as_ref()
            .map(WavProgress::alerts)
            .unwrap_or_default()
    }

    pub fn wav_frames(&self) -> u64 {
        self.master.as_ref().map_or(0, WavProgress::frames)
    }

    pub fn drive(&self) -> studio_audio::Drive {
        self.master
            .as_ref()
            .map(WavProgress::drive)
            .unwrap_or_default()
    }

    pub fn last_sent(&self) -> Option<Instant> {
        self.monitor.as_ref()?.progress.last_sent()
    }

    pub fn stream_status(&self) -> Option<StreamStatus> {
        self.monitor.as_ref().map(|m| m.progress.read())
    }

    pub fn reset_soundcheck(&mut self) {
        if self.take.is_none() && !self.stopping {
            self.mix.reset_meters();
            self.snapshot().status.clear_levels();
        }
    }

    pub fn video_target(&self) -> Option<u32> {
        self.monitor
            .as_ref()?
            .rate
            .as_ref()
            .map(|r| r.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub(crate) fn publisher_progress(&self) -> Option<&studio_stream::Progress> {
        self.monitor
            .as_ref()
            .filter(|m| m.rate.is_some())
            .map(|m| &m.progress)
    }

    pub fn stop_sending(&self) {
        if let Some(p) = self.publisher_progress() {
            p.stop_sending();
        }
    }

    fn finalising(&self, mut status: Status) -> Status {
        if let Some(monitor) = &self.monitor {
            status.stream_skipped = monitor.skipped();
            status.hardware |= monitor.hardware();
        }
        if status.done
            && self.saving_outputs(self.take.as_ref(), || {
                self.progress().is_some_and(|p| !p.finished())
                    || self
                        .clock
                        .as_ref()
                        .is_some_and(crate::clock::ClockObserver::pending)
            })
        {
            status.done = false;
            status.recording = false;
        }
        status
    }

    pub fn status(&self) -> Status {
        self.finalising(self.snapshot().status)
    }

    pub(crate) fn backup_clock_warning(&self) -> bool {
        self.clock
            .as_ref()
            .is_some_and(crate::clock::ClockObserver::backup_warning)
    }

    pub fn master_status(&self) -> Option<MasterStatus> {
        let master = self.master.as_ref()?;
        if let Some(Err(msg)) = master.result() {
            return Some(MasterStatus::Failed(msg));
        }
        if !master.finished()
            || self
                .clock
                .as_ref()
                .is_some_and(crate::clock::ClockObserver::pending)
        {
            return Some(MasterStatus::Writing);
        }
        Some(match master.result() {
            None => MasterStatus::Writing,
            Some(Err(msg)) => MasterStatus::Failed(msg),
            Some(Ok(0)) => MasterStatus::Failed(DISK),
            Some(Ok(n)) if !master.clean() => {
                if let Some(clock) = self.clock.as_ref() {
                    clock.wait_if_closing();
                }
                MasterStatus::CheckTiming(n)
            }
            Some(Ok(n)) => {
                if self
                    .clock
                    .as_ref()
                    .is_some_and(crate::clock::ClockObserver::wait_and_check)
                {
                    MasterStatus::CheckTiming(n)
                } else {
                    MasterStatus::Saved(n)
                }
            }
        })
    }
    pub fn preview(&self, bytes: &mut [u8], after: i64) -> Status {
        assert_eq!(bytes.len(), PREVIEW_BYTES);
        let s = self.snapshot();
        if s.status.preview > after && !s.pixels.is_empty() {
            bytes.copy_from_slice(&s.pixels)
        }
        self.finalising(s.status)
    }
    pub fn cue_error(&self) -> bool {
        self.take.as_ref().is_some_and(Take::cue_error)
    }

    pub fn folder(&self) -> Option<&Path> {
        self.take.as_ref().map(|t| t.dir.as_path())
    }
    pub fn stopping(&self) -> bool {
        self.stopping
    }
    pub(crate) fn progress(&self) -> Option<&studio_audio::WavProgress> {
        self.master.as_ref()
    }

    pub fn record_take(
        &mut self,
        parent: &Path,
        stream: Option<Stream>,
        backup: Option<&studio_audio::BackupFolder>,
    ) -> Result<(), &'static str> {
        let config = RecordConfig::for_profile(self.profile);
        self.record_take_with_config(parent, stream, backup, config, false)
    }

    pub fn record_take_with_config(
        &mut self,
        parent: &Path,
        stream: Option<Stream>,
        backup: Option<&studio_audio::BackupFolder>,
        config: RecordConfig,
        mirror_video: bool,
    ) -> Result<(), &'static str> {
        let status = self.status();
        if self.take.is_some() || self.stopping || !status.ready() {
            return Err(WAIT);
        }
        if status.camera_switching() || self.camera_switch().is_switching() {
            return Err("Wait for the camera switch to finish before recording.");
        }
        config.validate(self.profile)?;
        if stream.is_some()
            && let Some(issue) = status.stream_issue()
        {
            return Err(issue);
        }
        if status.has_audio() {
            self.mix.ready()?;
        }
        let dry_channels = self.mix.status().mix.map_or(0, |m| {
            m.tracks.dry.iter().filter(|&&ch| ch != 0).count() as u32
        });
        studio_audio::check_combined_space(
            parent,
            config.effective_bitrate_bps(self.profile),
            status.format,
            dry_channels,
        )?;
        let take = Take::prepare(parent, self.pattern, status.has_audio(), backup)?;
        let mirror_dir = if mirror_video {
            take.backup.clone()
        } else {
            None
        };
        let (wav, progress, extras, clock_observer, clock_tracker) =
            if let Some(fmt) = status.format {
                let (queue, progress, extras) =
                    self.mix
                        .open_recording(&take.dir, self.pattern, take.backup.as_deref())?;
                let (observer, tracker) = crate::clock::ClockTracker::start_with_format(
                    &take.dir,
                    take.backup.as_deref(),
                    fmt.rate,
                    fmt.channels,
                    "portable-master-pcm-clock",
                );
                (
                    Some(queue),
                    Some(progress),
                    extras,
                    Some(observer),
                    Some(tracker),
                )
            } else {
                (None, None, None, None, None)
            };
        let rehearsal = matches!(stream, Some(Stream::Rehearsal));
        let feed = stream.and_then(|stream| {
            let meta = crate::relay::StreamMeta {
                capture: self.profile,
                archive_codec: config.codec,
                stream_profile: config.stream_profile,
                stream_preset: config.preset(),
                requested_codec: config.stream_codec_pref(),
                audio_bitrate: config.audio_bitrate_pref(),
                audio_channels: status.format.map_or(0, |f| f.channels),
            };
            let (monitor, feed) =
                stream::Feed::start_with_meta(stream, &take.dir, status.format, config, Some(meta));
            self.monitor = Some(monitor);
            feed
        });
        let dir = take.dir.clone();
        self.commands
            .send(Command::Start(Box::new(Recording {
                archive_dir: dir,
                mirror_dir,
                format: status.format,
                config,
                wav,
                extras,
                clock: clock_tracker,
                stream: feed,
                rehearsal,
                simulate_movie_failure: self.pattern
                    && std::env::var("STUDIO_TEST_DRIVE").as_deref() == Ok("movie"),
            })))
            .map_err(|_| WAIT)?;
        self.master = progress;
        self.clock = clock_observer;
        self.take = Some(take);
        Ok(())
    }
    pub fn mark(&mut self, title: &str) -> Result<u64, &'static str> {
        let s = self.status();
        if !s.active()
            || (s.frames == 0 && s.milliseconds == 0)
            || self.stopping
            || title.trim().is_empty()
            || title.len() > 512
        {
            return Err("Wait for recording to start, then name the cue.");
        }
        self.take.as_mut().ok_or("No take selected.")?.mark(
            title,
            s.milliseconds,
            s.frames,
            0,
            s.format.map(|f| (s.master_frame, f.rate)),
        )?;
        Ok(s.milliseconds as u64)
    }
    pub fn stop(&mut self) {
        if !self.stopping {
            if let Some(p) = self.publisher_progress() {
                p.end_take();
            }
            self.stopping = true;
            if let Some(take) = &self.take {
                take.close_cues();
            }
            let _ = self.commands.send(Command::Stop);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop_sending();
        self.stop()
    }
}

struct PortableClockAudit {
    rate: u32,
    generated: bool,
    anchor: Option<Instant>,
    last_block_at: Option<Instant>,
    expected_pts: u64,
    max_block_frames: u64,
}

impl PortableClockAudit {
    fn new(rate: u32, generated: bool) -> Self {
        Self {
            rate: rate.max(1),
            generated,
            anchor: None,
            last_block_at: None,
            expected_pts: 0,
            max_block_frames: 0,
        }
    }

    fn observe(
        &mut self,
        tracker: &mut crate::clock::ClockTracker,
        now: Instant,
        block_frames: usize,
    ) {
        if block_frames == 0 {
            return;
        }
        if self.generated {
            let pts = i64::try_from(self.expected_pts).unwrap_or(i64::MAX);
            tracker.observe_accepted(pts, 0, block_frames);
            self.expected_pts = self.expected_pts.saturating_add(block_frames as u64);
            return;
        }
        let rate = u128::from(self.rate);
        let block = block_frames as u64;
        let block_us = (u128::from(block) * 1_000_000 / rate).min(i64::MAX as u128) as i64;
        let age_us = self.last_block_at.map_or(block_us, |prev| {
            now.saturating_duration_since(prev)
                .as_micros()
                .min(i64::MAX as u128) as i64
        });
        tracker.stage_delivery(age_us);
        self.max_block_frames = self.max_block_frames.max(block);
        let anchor = *self.anchor.get_or_insert_with(|| {
            now.checked_sub(Duration::from_micros(block_us.max(0) as u64))
                .unwrap_or(now)
        });
        let expected_end = self.expected_pts.saturating_add(block);
        let wall_end =
            ((now.saturating_duration_since(anchor).as_nanos() * rate) / 1_000_000_000) as i128;
        let drift = wall_end.saturating_sub(i128::from(expected_end));
        let tol = (i128::from(self.rate) / 20).max(2 * i128::from(self.max_block_frames));
        let observed_pts = if drift.abs() > tol {
            let shifted = (i128::from(self.expected_pts) + drift).clamp(0, i128::from(i64::MAX));
            shifted as i64
        } else {
            i64::try_from(self.expected_pts).unwrap_or(i64::MAX)
        };
        tracker.observe_accepted(observed_pts, 0, block_frames);
        self.expected_pts = (observed_pts.max(0) as u64).saturating_add(block);
        if drift.abs() > tol {
            let span_ns = (u128::from(self.expected_pts) * 1_000_000_000 / rate)
                .min(u128::from(u64::MAX)) as u64;
            self.anchor = now.checked_sub(Duration::from_nanos(span_ns)).or(Some(now));
        }
        self.last_block_at = Some(now);
    }
}

#[derive(Default)]
struct Clock {
    frames: u64,
    us: u64,
}

impl Clock {
    fn advance(&mut self, format: Option<Format>, count: usize, start: Instant) {
        self.us = if let Some(f) = format {
            self.frames += (count / usize::from(f.channels)) as u64;
            self.frames * 1_000_000 / u64::from(f.rate)
        } else {
            start.elapsed().as_micros() as u64
        };
    }
}

fn meters(
    s: &mut Status,
    samples: &[f32],
    format: Format,
    last_clip: &mut Option<Instant>,
) -> Result<(), &'static str> {
    if samples.is_empty() {
        return Ok(());
    }
    let [l, r] = s
        .soundcheck
        .observe(format, samples.iter().copied())
        .ok_or(SOUND)?;
    s.audio_buffers += 1;
    s.peak = l.max(s.peak * 95 / 100);
    s.peak_right = r.max(s.peak_right * 95 / 100);
    if l >= 32768 || r >= 32768 {
        s.clips += 1;
        *last_clip = Some(Instant::now());
    }
    if !s.recording && last_clip.is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) {
        s.clips = 0
    }
    Ok(())
}

fn relay_block(
    feed: &mut Option<stream::Feed>,
    us: u64,
    frame: Option<&Frame>,
    samples: &[f32],
    end_rehearsal: bool,
) {
    if let Some(sender) = feed.as_mut() {
        sender.push(us, frame, samples);
    }
    // Low space is reported on an accepted block. Include its samples
    // in the private stream, even after camera loss, before signalling EOF.
    if end_rehearsal && let Some(private) = feed.take() {
        private.finish();
    }
}

enum SwitchStage {
    ProbingCandidate(CameraFeed),
    RollingBack(CameraFeed),
}

struct PendingSwitch {
    prev_id: String,
    target_id: String,
    target_name: String,
    stage: SwitchStage,
}

fn run_with_opener(
    (mut camera, mut active_camera_id): (Option<CameraFeed>, Option<String>),
    source: Option<Source>,
    profile: VideoProfile,
    rx: mpsc::Receiver<Command>,
    shared: &Shared,
    mut processor: Mixer,
    mut opener: impl FnMut(&str, VideoProfile) -> CameraFeed,
) -> Result<(), &'static str> {
    let mut pattern = camera.is_none().then(|| Pattern::new_for_profile(profile));
    let previews = picture::previews(shared.clone(), profile.colour);
    let source_is_tone = source == Some(Source::Tone);
    let test_loss = std::env::var_os("STUDIO_TEST_LOSS").is_some();
    let mut input = source.map(studio_audio::Input::open).transpose()?;
    // Use one stereo programme at the device rate for movie, WAV and AAC.
    // Incompatible AAC rates retain the existing local recording path.
    let format = input.as_ref().map(|i| Format {
        rate: i.format.rate,
        channels: 2,
    });
    shared.lock().unwrap().status.format = format;
    let mut clock = Clock::default();
    let mut started = Instant::now();
    let mut last_audio = started;
    let mut last_preview = started;
    let mut last_clip = None;
    let mut samples = Vec::new();
    let mut raw = Vec::new();
    let mut extras: Option<Extras> = None;
    let mut wav: Option<WavQueue> = None;
    let mut clock_tracker: Option<crate::clock::ClockTracker> = None;
    let mut clock_audit = format.map(|f| PortableClockAudit::new(f.rate, source_is_tone));
    let mut rehearsal = false;
    let mut simulate_movie_failure = false;
    let mut movie_error = None;
    let mut output: Option<Output> = None;
    let mut feed: Option<stream::Feed> = None;
    let mut video_error = None;
    let mut held = None;
    let mut missed = 0i64;
    let mut had_camera_frame = false;
    let mut camera_absent = 0u8;
    let mut camera_losses = 0u64;
    let mut holding_frames = 0u64;
    let mut pending_switch: Option<PendingSwitch> = None;
    let mut slate_data: Option<Arc<[u8]>> = None;
    let mut last_holding_tick: Option<Instant> = None;
    let frame_interval = Duration::from_nanos(profile.frame_duration_ns().max(1));
    let result = loop {
        let cmd = rx.recv_timeout(Duration::from_millis(8));
        if let Some(input) = input.as_mut() {
            let recording = output.is_some();
            let processed = if source_is_tone {
                // Pulse the synthetic pair before routing. Never alter a device signal.
                if input.read(&mut raw).is_err() {
                    break Err(SOUND);
                }
                for (i, pair) in raw.chunks_exact_mut(2).enumerate() {
                    let frame = clock.frames + i as u64;
                    if frame % 48000 < 4800 {
                        pair[0] *= 3.;
                        pair[1] *= 3.;
                    }
                    if pattern.is_some() && test_loss {
                        match frame / 24000 {
                            2..=5 => pair[1] = 0.,
                            8..=11 | 20 => pair.fill(0.),
                            14..=17 => pair[0] = 0.,
                            _ => {}
                        }
                    }
                }
                if raw.is_empty() {
                    samples.clear();
                    Ok(false)
                } else {
                    processor.process(&raw, 2, 48000, &mut samples, recording, extras.as_mut())
                }
            } else {
                processor.read_device(input, &mut samples, recording, extras.as_mut())
            };
            match processed {
                Ok(true) => {
                    shared.lock().unwrap().status.clear_levels();
                    last_clip = None;
                }
                Ok(false) => (),
                Err(_) => break Err(SOUND),
            }
            if samples.is_empty() {
                if last_audio.elapsed() > Duration::from_secs(3) {
                    break Err(SOUND);
                }
            } else {
                last_audio = Instant::now();
                if let Some(queue) = &mut wav {
                    let block_frames = samples.len() / 2;
                    let pushed = queue.push(samples.clone());
                    if let Ok(drive) = pushed {
                        if let Some(ct) = clock_tracker.as_mut()
                            && let Some(audit) = clock_audit.as_mut()
                        {
                            audit.observe(ct, last_audio, block_frames);
                        }
                        if let Some(extra) = extras.as_mut() {
                            extra.accepted(drive, 0, block_frames);
                        }
                    }
                    match pushed {
                        Ok(drive) if drive.low_seconds.is_some() => {
                            movie_error = Some(crate::LOW_MOVIE);
                        }
                        Ok(drive) if drive.slow() => {
                            movie_error.get_or_insert(crate::SLOW_MOVIE);
                        }
                        Ok(_) => (),
                        Err(_) => {
                            // The movie may now be our only local sound copy.
                            if let Some(ct) = clock_tracker.take() {
                                ct.finish(false);
                            }
                            wav.take().unwrap().close(false);
                            extras = None;
                        }
                    }
                }
                let mut snapshot = shared.lock().unwrap();
                if let Err(e) = meters(
                    &mut snapshot.status,
                    &samples,
                    format.unwrap(),
                    &mut last_clip,
                ) {
                    break Err(e);
                }
            }
        }

        let us = clock.us;
        clock.advance(format, samples.len(), started);
        let end_rehearsal = rehearsal && movie_error == Some(crate::LOW_MOVIE);
        if video_error.is_none() {
            let mut fresh_frame: Option<Frame> = None;
            if let Some(sw) = pending_switch.take() {
                match sw.stage {
                    SwitchStage::ProbingCandidate(mut candidate) => match candidate.poll() {
                        Ok(Some(frame)) => {
                            drop(camera.take());
                            camera = Some(candidate);
                            had_camera_frame = true;
                            active_camera_id = Some(sw.target_id.clone());
                            camera_absent = 0;
                            {
                                let mut state = shared.lock().unwrap();
                                state.status.camera_absent = 0;
                                state.active_camera = Some(sw.target_id);
                                state.switch_state = CameraSwitch::Switched {
                                    camera: Some(sw.target_name),
                                };
                            }
                            fresh_frame = Some(frame);
                        }
                        Ok(None) => {
                            pending_switch = Some(PendingSwitch {
                                prev_id: sw.prev_id,
                                target_id: sw.target_id,
                                target_name: sw.target_name,
                                stage: SwitchStage::ProbingCandidate(candidate),
                            });
                        }
                        Err(_) => {
                            drop(candidate);
                            if camera.is_some() && camera_absent == 0 {
                                let mut state = shared.lock().unwrap();
                                state.status.camera_absent = 0;
                                state.switch_state = CameraSwitch::Stayed {
                                    target: Some(sw.target_name),
                                    reason: "camera unavailable",
                                };
                            } else {
                                let rb = opener(&sw.prev_id, profile);
                                camera_absent = 2;
                                shared.lock().unwrap().status.camera_absent = 2;
                                pending_switch = Some(PendingSwitch {
                                    prev_id: sw.prev_id,
                                    target_id: sw.target_id,
                                    target_name: sw.target_name,
                                    stage: SwitchStage::RollingBack(rb),
                                });
                            }
                        }
                    },
                    SwitchStage::RollingBack(mut rb) => match rb.poll() {
                        Ok(Some(frame)) => {
                            drop(camera.take());
                            camera = Some(rb);
                            had_camera_frame = true;
                            active_camera_id = Some(sw.prev_id.clone());
                            camera_absent = 0;
                            {
                                let mut state = shared.lock().unwrap();
                                state.status.camera_absent = 0;
                                state.active_camera = Some(sw.prev_id);
                                state.switch_state = CameraSwitch::RolledBack {
                                    target: Some(sw.target_name),
                                    reason: "camera unavailable",
                                };
                            }
                            fresh_frame = Some(frame);
                        }
                        Ok(None) => {
                            pending_switch = Some(PendingSwitch {
                                prev_id: sw.prev_id,
                                target_id: sw.target_id,
                                target_name: sw.target_name,
                                stage: SwitchStage::RollingBack(rb),
                            });
                        }
                        Err(_) => {
                            drop(rb);
                            drop(camera.take());
                            if camera_absent != 1 {
                                camera_losses = camera_losses.saturating_add(1);
                            }
                            camera_absent = 1;
                            let mut state = shared.lock().unwrap();
                            state.status.camera_absent = 1;
                            state.status.camera_losses = camera_losses;
                            state.switch_state = CameraSwitch::RollbackFailed {
                                target: Some(sw.target_name),
                                reason: "camera unavailable",
                            };
                        }
                    },
                }
            }

            if fresh_frame.is_none() {
                if let Some(feed) = &mut camera {
                    match feed.poll() {
                        Ok(Some(frame)) => {
                            had_camera_frame = true;
                            if camera_absent != 0 {
                                camera_absent = 0;
                                shared.lock().unwrap().status.camera_absent = 0;
                            }
                            fresh_frame = Some(frame);
                        }
                        Ok(None) => (),
                        Err(e) => {
                            if format.is_none() || !had_camera_frame {
                                video_error = Some(e);
                            } else {
                                drop(camera.take());
                                if pending_switch.is_some() {
                                    camera_absent = 2;
                                    shared.lock().unwrap().status.camera_absent = 2;
                                } else {
                                    camera_absent = 1;
                                    camera_losses = camera_losses.saturating_add(1);
                                    let mut state = shared.lock().unwrap();
                                    state.status.camera_absent = 1;
                                    state.status.camera_losses = camera_losses;
                                }
                            }
                        }
                    }
                } else if let Some(pat) = pattern.as_mut() {
                    fresh_frame = pat.frame(us);
                }
            }

            if fresh_frame.is_none()
                && camera.is_none()
                && pattern.is_none()
                && video_error.is_none()
                && camera_absent > 0
                && last_holding_tick.is_none_or(|t| t.elapsed() >= frame_interval)
            {
                last_holding_tick = Some(Instant::now());
                holding_frames = holding_frames.saturating_add(1);
                shared.lock().unwrap().status.holding_frames = holding_frames;
                fresh_frame = Some(Frame {
                    data: slate_data
                        .get_or_insert_with(|| picture::holding_slate_data(profile))
                        .clone(),
                    width: profile.width,
                    height: profile.height,
                    pixel_format: profile.pixel_format,
                    missed: 0,
                });
            }

            if let Some(frame) = fresh_frame {
                // Preview needs a second JPEG decode. Give that CPU time
                // back to the stream while there is queued audio.
                if !feed.as_ref().is_some_and(stream::Feed::busy)
                    || last_preview.elapsed() >= Duration::from_millis(125)
                {
                    match previews.try_send(frame.clone()) {
                        Ok(()) => last_preview = Instant::now(),
                        Err(mpsc::TrySendError::Disconnected(_)) => {
                            video_error = Some(picture::CAMERA)
                        }
                        Err(mpsc::TrySendError::Full(_)) => (),
                    }
                }
                if let Some(old) = held.replace(frame) {
                    missed += i64::from(old.missed) + 1
                }
            }

            if let Some(out) = &mut output
                && video_error.is_none()
                && (format.is_none() || !samples.is_empty())
            {
                // Replace only an outgoing frame, after the independent
                // preview tap. The prepared picture goes to both encoders.
                if let Some(frame) = &mut held {
                    let (card_opt, title_opt) = {
                        let st = shared.lock().unwrap();
                        (st.card.clone(), st.title.clone())
                    };
                    if let Some(card) = card_opt {
                        frame.data = card;
                        frame.width = profile.width;
                        frame.height = profile.height;
                        frame.pixel_format = profile.pixel_format;
                    } else if let Some(title) = title_opt
                        && let Some(updated) = title.lock().unwrap().composite_frame(
                            &frame.data,
                            frame.width,
                            frame.height,
                            frame.pixel_format,
                            profile.colour,
                            us,
                        )
                    {
                        frame.data = updated;
                    }
                }
                relay_block(&mut feed, us, held.as_ref(), &samples, end_rehearsal);
                if movie_error.is_none() {
                    let pushed = if simulate_movie_failure && us >= 2_000_000 {
                        Err(crate::FAILED_MOVIE)
                    } else {
                        out.push(us, clock.us, held.take(), &samples)
                    };
                    match pushed {
                        Ok(dropped) => missed += dropped,
                        Err(e) => movie_error = Some(e),
                    }
                }
                if let Some(e) = movie_error {
                    held = None;
                    out.close();
                    if wav.is_none() && feed.is_none() {
                        break Err(e);
                    }
                }
            }
            if let Some(e) = video_error {
                if format.is_none() || (wav.is_none() && feed.is_none()) {
                    break Err(e);
                }
                // Keep recording and cueing the selected mixer after camera loss.
                if let Some(out) = &mut output {
                    out.close()
                }
                camera = None;
                shared.lock().unwrap().status.video_error = Some(e);
            }
        }
        if video_error.is_some() && !samples.is_empty() {
            relay_block(&mut feed, us, None, &samples, end_rehearsal);
        }
        if output.is_some() {
            let mut state = shared.lock().unwrap();
            state.status.milliseconds = (clock.us / 1000) as i64;
            state.status.master_frame = clock.frames;
            state.status.dropped = missed;
            state.status.movie_error = movie_error;
        }
        match cmd {
            Ok(Command::Start(files)) => {
                feed = files.stream;
                wav = files.wav;
                extras = files.extras;
                clock_tracker = files.clock;
                clock_audit = format.map(|f| PortableClockAudit::new(f.rate, source_is_tone));
                rehearsal = files.rehearsal;
                simulate_movie_failure = files.simulate_movie_failure;
                match Output::start_with_archive(
                    &files.archive_dir,
                    files.mirror_dir.as_deref(),
                    files.format,
                    profile,
                    files.config,
                    shared.clone(),
                ) {
                    Ok(started_out) => output = Some(started_out),
                    Err(e) => {
                        if let Some(ct) = clock_tracker.take() {
                            ct.finish(false);
                        }
                        if let Some(w) = wav.take() {
                            w.close(false);
                        }
                        if let Some(mut ex) = extras.take() {
                            ex.close(false);
                        }
                        break Err(e);
                    }
                }
                clock = Clock::default();
                started = Instant::now();
                held = None;
                missed = 0;
                camera_losses = u64::from(camera_absent == 1);
                holding_frames = 0;
                if let Some(pattern) = &mut pattern {
                    pattern.reset()
                }
                let mut state = shared.lock().unwrap();
                state.status.recording = true;
                state.status.camera_losses = camera_losses;
                state.status.holding_frames = 0;
                state.status.movie_skipped = 0;
                state.status.clear_levels();
                last_clip = None;
            }
            Ok(Command::SwitchCamera { id, name }) => {
                if pending_switch.is_none()
                    && let Some(prev_id) = active_camera_id.clone()
                {
                    let candidate = opener(&id, profile);
                    if camera.is_none() {
                        camera_absent = 2;
                        shared.lock().unwrap().status.camera_absent = 2;
                    }
                    pending_switch = Some(PendingSwitch {
                        prev_id,
                        target_id: id,
                        target_name: name,
                        stage: SwitchStage::ProbingCandidate(candidate),
                    });
                }
            }
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    };
    if let Some(feed) = feed
        && result.is_ok()
    {
        feed.finish()
    }
    if let Some(sw) = pending_switch.take() {
        drop(sw);
    }
    if let Some(old) = shared.lock().unwrap().title.take() {
        old.lock().unwrap().end();
    }
    drop(camera);
    drop(input);
    if let Some(ct) = clock_tracker.take() {
        ct.finish(result.is_ok());
    }
    if let Some(wav) = wav {
        wav.close(result.is_ok());
    }
    if let Some(mut extras) = extras {
        extras.close(result.is_ok());
    }
    let movie_result = output.map_or(Ok(()), Output::finish);
    result.and(movie_result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env::temp_dir, fs};

    fn wait(s: &Session, check: impl Fn(Status) -> bool) -> Status {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let status = s.status();
            if check(status) {
                return status;
            }
            assert!(Instant::now() < end && !status.finished(), "{status:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn low_space_rehearsal_includes_the_warning_block_before_eof() {
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let take = Take::new(&temp_dir(), true).unwrap();
        take.close_cues();
        let profile = VideoProfile {
            pixel_format: PixelFormat::Mjpeg,
            ..VideoProfile::HD720P30
        };
        let (monitor, mut feed) =
            stream::Feed::start(Stream::Rehearsal, &take.dir, Some(format), profile);
        let mut pattern = Pattern::new();
        let silence = vec![0.0; 2 * 96_000];
        let note: Vec<_> = (0..4800)
            .flat_map(|i| {
                let t = i as f32 * std::f32::consts::TAU / 48000.;
                [(440. * t).sin() * 0.25, (880. * t).sin() * 0.125]
            })
            .collect();
        relay_block(&mut feed, 0, pattern.frame(0).as_ref(), &silence, false);
        assert!(feed.is_some());
        // Only this final block carries the pilots, with no new JPEG.
        relay_block(&mut feed, 2_000_000, None, &note, true);
        assert!(feed.is_none());
        let start = Instant::now();
        while !monitor.progress.read().finished() {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(10));
        }
        let result = monitor.progress.read();
        assert!(
            matches!(result, StreamStatus::Saved(n) if n > 0),
            "{result:?}"
        );
        let bytes = fs::read(take.dir.join("Stream.mp4")).unwrap();
        let dir = take.dir.clone();
        drop(take);
        fs::remove_dir_all(dir).unwrap();

        // Compare the independently encoded PCM with the actual private
        // RTMP receiver file, including overlap and the partial last unit.
        let mut encoder = codecs::Music::new(format).unwrap();
        let mut rest = bytes.as_slice();
        let mut count = 0_u64;
        let mut check = |ms, packet| {
            let studio_stream::Packet::Sound(aac) = packet else {
                panic!("expected AAC")
            };
            assert_eq!(ms, count * 1024 / 48);
            let pos = rest
                .windows(aac.len())
                .position(|part| part == aac)
                .unwrap_or_else(|| panic!("missing AAC unit {count}"));
            rest = &rest[pos + aac.len()..];
            count += 1;
            Ok(())
        };
        encoder.push(&silence, &mut check).unwrap();
        encoder.push(&note, &mut check).unwrap();
        encoder.finish(check).unwrap();
        assert_eq!(count, 1 + 100_800_u64.div_ceil(1024));
    }

    #[test]
    fn dropped_camera_keeps_the_sound_clock_and_last_cues_alive() {
        let profile = VideoProfile {
            pixel_format: PixelFormat::Mjpeg,
            ..VideoProfile::HD720P30
        };
        let mut pattern = Pattern::new();
        let jpeg = pattern.frame(0).unwrap().data;
        let (camera, tx) = CameraFeed::fixture();
        let mut s = Session::launch(
            Some(camera),
            Some("cam-a".into()),
            Some(Source::Tone),
            profile,
            |id, prof| CameraFeed::open(id.to_owned(), prof),
        );
        tx.send(Frame {
            data: jpeg.clone(),
            width: 1280,
            height: 720,
            pixel_format: PixelFormat::Mjpeg,
            missed: 0,
        })
        .unwrap();
        wait(&s, Status::ready);
        assert!(s.folder().is_none());
        s.record(&temp_dir()).unwrap();
        wait(&s, Status::active);
        tx.send(Frame {
            data: jpeg,
            width: 1280,
            height: 720,
            pixel_format: PixelFormat::Mjpeg,
            missed: 1,
        })
        .unwrap();
        wait(&s, |s| s.frames > 0);
        drop(tx);
        let lost = wait(&s, |s| s.camera_absent());
        assert_eq!(lost.camera_losses, 1);
        assert!(lost.camera_notice().is_some());
        let later = wait(&s, |s| {
            s.milliseconds >= lost.milliseconds + 350 && s.holding_frames > lost.holding_frames
        });
        assert!(later.frames > lost.frames);
        assert!(s.mark("Still singing").unwrap() >= 350);
        assert_eq!(s.master_status(), Some(MasterStatus::Writing));
        s.stop();
        let end = wait(&s, Status::finished);
        assert_eq!(end.error(), None);
        assert!(end.camera_notice().is_some());
        let Some(MasterStatus::Saved(count)) = s.master_status() else {
            panic!("lost the master")
        };
        let dir = s.folder().unwrap().to_owned();
        drop(s);
        let wav = fs::read(dir.join("Audio-001.wav")).unwrap();
        let log = fs::read_to_string(dir.join("Cues.jsonl")).unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(log.contains("Still singing"));
        assert_eq!(count / 48, end.milliseconds as u64);
        assert_eq!(wav.len(), 60 + count as usize * 6);
        assert!(wav[wav.len() - 4800..].iter().any(|&b| b != 0));
    }

    #[test]
    fn live_camera_switch_handles_success_stayed_rollback_and_rollback_failed() {
        use std::collections::VecDeque;
        let profile = VideoProfile {
            pixel_format: PixelFormat::Mjpeg,
            ..VideoProfile::HD720P30
        };
        let mut pat = Pattern::new();
        let jpeg = pat.frame(0).unwrap().data;
        let frame = move |missed| Frame {
            data: jpeg.clone(),
            width: 1280,
            height: 720,
            pixel_format: PixelFormat::Mjpeg,
            missed,
        };
        let cam_a = Device::camera("Cam A".into(), "cam-a".into());
        let cam_b = Device::camera("Cam B".into(), "cam-b".into());
        let cam_bad = Device::camera("Cam Bad".into(), "cam-bad".into());

        // Fixture feeds queue for opened replacement cameras:
        // 1) "cam-b" succeeds cleanly
        // 2) "cam-bad" fails -> Stayed (while cam-b is still healthy)
        // 3) "cam-bad" fails while cam-b also dropped -> rollback opens "cam-b" and succeeds (RolledBack)
        // 4) "cam-bad" fails while cam-b dropped -> rollback "cam-b" fails too (RollbackFailed + holding slate)
        let (tx_b_good, rx_b_good) = mpsc::sync_channel::<Result<Frame, ()>>(4);
        let (tx_b_rb, rx_b_rb) = mpsc::sync_channel::<Result<Frame, ()>>(4);
        type PlannedFeed = (&'static str, Box<dyn FnOnce() -> CameraFeed + Send>);
        let mut plan: VecDeque<PlannedFeed> = VecDeque::new();
        {
            let f1 = frame(0);
            plan.push_back((
                "cam-b",
                Box::new(move || {
                    let (feed, tx) = CameraFeed::fixture();
                    tx.send(f1).unwrap();
                    thread::spawn(move || {
                        for item in rx_b_good {
                            match item {
                                Ok(fr) => {
                                    if tx.send(fr).is_err() {
                                        break;
                                    }
                                }
                                Err(()) => break,
                            }
                        }
                    });
                    feed
                }),
            ));
        }
        plan.push_back((
            "cam-bad",
            Box::new(|| {
                let (feed, tx) = CameraFeed::fixture();
                drop(tx);
                feed
            }),
        ));
        plan.push_back((
            "cam-bad",
            Box::new(|| {
                let (feed, tx) = CameraFeed::fixture();
                drop(tx);
                feed
            }),
        ));
        let f_rb = frame(0);
        plan.push_back((
            "cam-b",
            Box::new(move || {
                let (feed, tx) = CameraFeed::fixture();
                tx.send(f_rb).unwrap();
                thread::spawn(move || {
                    for item in rx_b_rb {
                        match item {
                            Ok(fr) => {
                                if tx.send(fr).is_err() {
                                    break;
                                }
                            }
                            Err(()) => break,
                        }
                    }
                });
                feed
            }),
        ));
        plan.push_back((
            "cam-bad",
            Box::new(|| {
                let (feed, tx) = CameraFeed::fixture();
                drop(tx);
                feed
            }),
        ));
        plan.push_back((
            "cam-b",
            Box::new(|| {
                let (feed, tx) = CameraFeed::fixture();
                drop(tx);
                feed
            }),
        ));
        let shared_plan = Arc::new(Mutex::new(plan));

        let (cam0, tx0) = CameraFeed::fixture();
        tx0.send(frame(0)).unwrap();
        let opener_plan = shared_plan.clone();
        let mut s = Session::launch(
            Some(cam0),
            Some("cam-a".into()),
            Some(Source::Tone),
            profile,
            move |id, _| {
                let (expected, build) = opener_plan
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| panic!("unexpected camera open for {id}"));
                assert_eq!(id, expected);
                build()
            },
        );
        wait(&s, Status::ready);
        s.record(&temp_dir()).unwrap();
        wait(&s, Status::active);
        assert_eq!(s.active_camera_id(), Some("cam-a"));
        assert!(s.switch_camera(&cam_a).is_err());

        // 1) Successful switch to Cam B.
        s.switch_camera(&cam_b).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(s.camera_switch(), CameraSwitch::Switched { .. }) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(s.active_camera_id(), Some("cam-b"));
        tx_b_good.send(Ok(frame(0))).unwrap();

        // 2) Failed switch while Cam B is healthy -> Stayed on Cam B.
        s.switch_camera(&cam_bad).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(s.camera_switch(), CameraSwitch::Stayed { .. }) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(s.active_camera_id(), Some("cam-b"));

        // 3) Lose Cam B then attempt switch to Cam Bad -> RolledBack to Cam B.
        drop(tx_b_good);
        wait(&s, |st| st.camera_absent());
        s.switch_camera(&cam_bad).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(s.camera_switch(), CameraSwitch::RolledBack { .. }) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(s.active_camera_id(), Some("cam-b"));

        // 4) Lose Cam B then switch to Cam Bad when rollback Cam B also fails -> RollbackFailed.
        drop(tx_b_rb);
        wait(&s, |st| st.camera_absent());
        s.switch_camera(&cam_bad).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(s.camera_switch(), CameraSwitch::RollbackFailed { .. }) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        wait(&s, |st| st.holding_frames > 0 && st.camera_absent());

        s.stop();
        let end = wait(&s, Status::finished);
        assert_eq!(end.error(), None);
        let Some(MasterStatus::Saved(_)) = s.master_status() else {
            panic!("lost the master during camera switching");
        };
        let dir = s.folder().unwrap().to_owned();
        drop(s);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn portable_lower_third_tally_transitions_through_fade_hide_and_card_cut() {
        use crate::lower_third::TitleState;
        let profile = VideoProfile::FHD1080P60;
        let mut s = Session::open_with_profile(Input::Pattern { tone: true }, profile).unwrap();
        wait(&s, Status::ready);
        s.record(&temp_dir()).unwrap();
        wait(&s, Status::active);

        let mut tally = s.show_lower_third("Nocturne", "Op. 9 No. 2", true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        while !matches!(tally.status(), TitleState::Applied) {
            assert!(Instant::now() < deadline, "last tally {:?}", tally.status());
            thread::sleep(Duration::from_millis(15));
        }

        // Clearing immediately ends the active tally.
        s.set_lower_third("", "").unwrap();
        assert_eq!(tally.status(), TitleState::Ended);

        // Showing again and cutting to a SceneCard also ends the title immediately.
        let mut second = s.show_lower_third("Encore", "", false).unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        while !matches!(second.status(), TitleState::Applied) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(15));
        }
        let card = crate::SceneCard::from_rgb_sized(&vec![0u8; 1280 * 720 * 3], 1280, 720).unwrap();
        s.cut_card(Some(&card)).unwrap();
        assert_eq!(second.status(), TitleState::Ended);

        s.stop();
        let end = wait(&s, Status::finished);
        assert_eq!(end.error(), None);
        let dir = s.folder().unwrap().to_owned();
        drop(s);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_camera_that_never_opens_cannot_create_a_take() {
        let (camera, tx) = CameraFeed::fixture();
        drop(tx);
        let mut s = Session::launch(
            Some(camera),
            Some("cam-missing".into()),
            None,
            VideoProfile::HD720P30,
            |id, prof| CameraFeed::open(id.to_owned(), prof),
        );
        let status = wait(&s, Status::finished);
        assert_eq!(status.error(), Some(picture::CAMERA));
        assert!(s.record(&temp_dir()).is_err());
        assert!(s.folder().is_none());
    }

    #[test]
    fn unsupported_rate_only_blocks_streaming() {
        let mut s = Status {
            preview: 1,
            audio_buffers: 1,
            ..Status::default()
        };
        assert!(s.stream_issue().is_none());
        for rate in [44100, 48000, 96000] {
            s.format = Some(Format { rate, channels: 2 });
            assert_eq!(s.stream_issue().is_none(), rate != 96000);
            assert!(s.ready());
        }
    }

    #[test]
    fn mono_clock_and_peak_hold_follow_the_input() {
        let mut clock = Clock::default();
        let mut status = Status::default();
        let mut clip = None;
        let format = Format {
            rate: 44100,
            channels: 1,
        };
        for _ in 0..100 {
            clock.advance(Some(format), 441, Instant::now());
        }
        assert_eq!(clock.us, 1_000_000);
        meters(&mut status, &[0.1, -1., 0.5], format, &mut clip).unwrap();
        assert_eq!(
            (status.peak, status.peak_right, status.clips),
            (32768, 0, 1)
        );
        clip = Some(Instant::now() - Duration::from_secs(2));
        status.recording = true;
        meters(&mut status, &[0.1], format, &mut clip).unwrap();
        assert_eq!(status.clips, 1);
        status.recording = false;
        meters(&mut status, &[0.1], format, &mut clip).unwrap();
        assert_eq!(status.clips, 0);
    }

    #[test]
    fn portable_dynamic_profiles_and_mkv_colour_metadata() {
        for profile in [
            VideoProfile::HD720P30,
            VideoProfile::FHD1080P60,
            VideoProfile::UHD4K60,
            VideoProfile::UHD4K60_HDR_HLG,
        ] {
            let mut pattern = Pattern::new_for_profile(profile);
            let frame = pattern.frame(0).expect("initial pattern frame");
            assert_eq!(frame.width, profile.width);
            assert_eq!(frame.height, profile.height);
            assert_eq!(frame.pixel_format, profile.pixel_format);
            assert_eq!(
                frame.data.len(),
                profile
                    .pixel_format
                    .buffer_bytes(profile.width, profile.height)
            );
            let take = Take::new(&temp_dir(), false).unwrap();
            let format = Format {
                rate: 48000,
                channels: 2,
            };
            let mut movie = mkv::Movie::new(&take.dir, Some(format), profile).unwrap();
            movie.write(0, &frame.data, &[0; 6]).unwrap();
            movie.finish(33_333).unwrap();
            let mkv_bytes = fs::read(take.dir.join("Video-001.mkv")).unwrap();
            assert!(mkv_bytes.windows(14).any(|w| w == b"V_UNCOMPRESSED"));
            let dir = take.dir.clone();
            drop(take);
            fs::remove_dir_all(dir).unwrap();
        }
        // Rolling parts & non-blocking mirror verification.
        let root = Take::new(&temp_dir(), false).unwrap();
        let mirror_dir = root.dir.join("mirror");
        fs::create_dir(&mirror_dir).unwrap();
        let mut pat = Pattern::new_for_profile(VideoProfile::HD720P30);
        let frame = pat.frame(0).unwrap();
        let fmt = Format {
            rate: 48000,
            channels: 2,
        };
        let mut rolled =
            mkv::Movie::new_with_part_limit(&root.dir, Some(fmt), VideoProfile::HD720P30, 1)
                .unwrap();
        rolled.write(0, &frame.data, &[0; 6]).unwrap();
        rolled.write(33_333, &frame.data, &[0; 6]).unwrap();
        assert_eq!(rolled.parts(), 2);
        rolled.finish(66_666).unwrap();
        assert!(root.dir.join("Video-001.mkv").is_file());
        assert!(root.dir.join("Video-002.mkv").is_file());

        let mirror_movie = mkv::Movie::new(&mirror_dir, Some(fmt), VideoProfile::HD720P30).unwrap();
        let primary_movie = mkv::Movie::new(&root.dir, Some(fmt), VideoProfile::HD720P30);
        // Video-001.mkv already exists so create_new(true) refuses overwriting it.
        assert!(primary_movie.is_err());
        let mirror_sub = mirror_dir.join("sub");
        fs::create_dir(&mirror_sub).unwrap();
        let primary2 = mkv::Movie::new(&mirror_sub, Some(fmt), VideoProfile::HD720P30).unwrap();
        let mut out = Output::start(primary2, Some(mirror_movie), Shared::default());
        out.push(0, 33_333, Some(frame), &[0.0; 128]).unwrap();
        out.finish().unwrap();
        assert!(mirror_sub.join("Video-001.mkv").is_file());
        assert!(mirror_dir.join("Video-001.mkv").is_file());
        let dir = root.dir.clone();
        drop(root);
        fs::remove_dir_all(dir).unwrap();

        let mut pic = codecs::Picture::new(8_000_000, VideoProfile::FHD1080P60).unwrap();
        let mut fhd = Pattern::new_for_profile(VideoProfile::FHD1080P60);
        let pkt = pic
            .encode(&fhd.frame(0).unwrap(), 0, 8_000_000)
            .unwrap()
            .expect("1080p keyframe");
        assert!(matches!(
            pkt,
            studio_stream::Packet::Picture { avcc: Some(_), .. }
        ));
    }

    #[test]
    fn portable_clock_audit_writes_clean_log_and_flags_live_discontinuity() {
        let root = Take::new(&temp_dir(), false).unwrap();
        let backup = root.dir.join("backup");
        fs::create_dir(&backup).unwrap();

        let (obs, mut tracker) = crate::clock::ClockTracker::start_with_format(
            &root.dir,
            Some(&backup),
            48_000,
            2,
            "portable-master-pcm-clock",
        );
        let mut audit = PortableClockAudit::new(48_000, false);
        let t0 = Instant::now();
        audit.observe(&mut tracker, t0, 960);
        audit.observe(&mut tracker, t0 + Duration::from_millis(20), 960);
        audit.observe(&mut tracker, t0 + Duration::from_millis(45), 960);
        tracker.finish(true);
        assert!(!obs.wait_and_check());
        assert!(!obs.backup_warning());

        let log_raw = fs::read_to_string(root.dir.join(crate::clock::FILE_NAME)).unwrap();
        let lines: Vec<serde_json::Value> = log_raw
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["scope"], "portable-master-pcm-clock");
        assert_eq!(lines[0]["sample_rate"], 48_000);
        assert_eq!(lines[1]["quality"], "clean");
        assert_eq!(lines[1]["check_timing"], false);
        assert_eq!(lines[1]["discontinuities"], 0);
        assert_eq!(lines[1]["total_frames"], 2880);

        // Second check: simulated 400 ms stall on live portable audit flags check_timing.
        let stall_dir = root.dir.join("stall");
        let stall_backup = root.dir.join("stall-backup");
        fs::create_dir(&stall_dir).unwrap();
        fs::create_dir(&stall_backup).unwrap();
        let (obs2, mut tracker2) = crate::clock::ClockTracker::start_with_format(
            &stall_dir,
            Some(&stall_backup),
            44_100,
            2,
            "portable-master-pcm-clock",
        );
        let mut audit2 = PortableClockAudit::new(44_100, false);
        let t1 = Instant::now();
        audit2.observe(&mut tracker2, t1, 882);
        audit2.observe(&mut tracker2, t1 + Duration::from_millis(420), 882);
        audit2.observe(&mut tracker2, t1 + Duration::from_millis(440), 882);
        tracker2.finish(true);
        assert!(obs2.wait_and_check());
        assert!(obs2.backup_warning());
        let lines2: Vec<serde_json::Value> =
            fs::read_to_string(stall_dir.join(crate::clock::FILE_NAME))
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
        assert_eq!(lines2[0]["sample_rate"], 44_100);
        assert_eq!(lines2[1]["kind"], "discontinuity");
        assert_eq!(lines2.last().unwrap()["quality"], "check_timing");
        assert_eq!(lines2.last().unwrap()["check_timing"], true);
        assert_eq!(lines2.last().unwrap()["discontinuities"], 1);

        let dir = root.dir.clone();
        drop(root);
        fs::remove_dir_all(dir).unwrap();
    }
}
