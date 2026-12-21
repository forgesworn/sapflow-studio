//! Local ingest for 720p Motion JPEG cameras on Linux and Windows.
mod codecs;
mod mkv;
#[cfg(target_os = "linux")]
#[path = "portable/linux.rs"]
mod native;
#[cfg(windows)]
#[path = "portable/windows.rs"]
mod native;
mod output;
mod picture;
mod stream;

use crate::{Input, MasterStatus, PREVIEW_BYTES, Stream, StreamStatus, Take};
use output::Output;
use picture::{CameraFeed, Pattern};
use std::{
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use studio_audio::{
    Format, Source, WavProgress, WavQueue,
    programme::{Control, Extras, Mixer},
};

const MAX_JPEG: usize = 4 * 1024 * 1024;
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
}

pub fn devices() -> Vec<Device> {
    let mut devices = native::devices();
    if !devices.is_empty() {
        devices.extend(studio_audio::devices().into_iter().map(|source| Device {
            name: source.label().to_owned(),
            audio: true,
            id: String::new(),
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
    pub stream_skipped: u64,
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
    recording: bool,
    done: bool,
}

impl Status {
    pub fn audio_format(self) -> Option<Format> {
        self.format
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

struct Frame {
    jpeg: Arc<[u8]>,
    missed: u32,
}

#[derive(Default)]
struct Snapshot {
    status: Status,
    card: Option<Arc<[u8]>>,
    pixels: Vec<u8>,
}
type Shared = Arc<Mutex<Snapshot>>;

struct Recording {
    movie: mkv::Movie,
    wav: Option<WavQueue>,
    extras: Option<Extras>,
    rehearsal: bool,
    simulate_movie_failure: bool,
    stream: Option<stream::Feed>,
}

enum Command {
    Start(Box<Recording>),
    Stop,
}

pub struct Session {
    pub(crate) pattern: bool,
    pub(crate) mix: Control,
    take: Option<Take>,
    shared: Shared,
    commands: mpsc::Sender<Command>,
    worker: thread::JoinHandle<()>,
    stopping: bool,
    monitor: Option<stream::Monitor>,
    master: Option<WavProgress>,
}

impl Session {
    pub fn open(input: Input<'_>) -> Result<Self, &'static str> {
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
        Ok(Self::launch(id.map(CameraFeed::open), source))
    }
    fn launch(camera: Option<CameraFeed>, source: Option<Source>) -> Self {
        let pattern = camera.is_none();
        let shared = Shared::default();
        let state = shared.clone();
        let (commands, rx) = mpsc::channel();
        let (mix, processor) = studio_audio::programme::programme();
        let worker = thread::spawn(move || {
            let result = run(camera, source, rx, &state, processor);
            let mut state = state.lock().unwrap();
            state.status.error = result
                .err()
                .or(state.status.video_error)
                .or(state.status.movie_error);
            state.status.done = true;
        });
        Self {
            pattern,
            mix,
            take: None,
            shared,
            commands,
            worker,
            stopping: false,
            monitor: None,
            master: None,
        }
    }

    pub(crate) fn select_card(&self, card: Option<&crate::SceneCard>) -> Result<(), &'static str> {
        let mut state = self.snapshot();
        if !state.status.active() || state.status.video_error.is_some() {
            return Err("Could not change the picture. Check the take and try again.");
        }
        state.card = card.map(|c| c.0.clone());
        Ok(())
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
        }
        if status.done
            && self.saving_outputs(self.take.as_ref(), || {
                self.progress().is_some_and(|p| !p.finished())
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
    pub fn master_status(&self) -> Option<MasterStatus> {
        let master = self.master.as_ref()?;
        Some(match master.result() {
            None => MasterStatus::Writing,
            Some(Err(msg)) => MasterStatus::Failed(msg),
            Some(Ok(0)) => MasterStatus::Failed(DISK),
            Some(Ok(n)) if !master.clean() => MasterStatus::CheckTiming(n),
            Some(Ok(n)) => MasterStatus::Saved(n),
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
        let status = self.status();
        if self.take.is_some() || self.stopping || !status.ready() {
            return Err(WAIT);
        }
        if stream.is_some()
            && let Some(issue) = status.stream_issue()
        {
            return Err(issue);
        }
        if status.has_audio() {
            self.mix.ready()?;
        }
        studio_audio::check_movie_space(parent, status.format)?;
        let take = Take::prepare(parent, self.pattern, status.has_audio(), backup)?;
        let movie = mkv::Movie::new(&take.dir, status.format).map_err(|_| output::MOVIE)?;
        let (wav, progress, extras) = if status.has_audio() {
            let (queue, progress, extras) =
                self.mix
                    .open_recording(&take.dir, self.pattern, take.backup.as_deref())?;
            (Some(queue), Some(progress), extras)
        } else {
            (None, None, None)
        };
        let rehearsal = matches!(stream, Some(Stream::Rehearsal));
        let feed = stream.and_then(|stream| {
            let (monitor, feed) = stream::Feed::start(stream, &take.dir, status.format);
            self.monitor = Some(monitor);
            feed
        });
        self.commands
            .send(Command::Start(Box::new(Recording {
                movie,
                wav,
                extras,
                stream: feed,
                rehearsal,
                simulate_movie_failure: self.pattern
                    && std::env::var("STUDIO_TEST_DRIVE").as_deref() == Ok("movie"),
            })))
            .map_err(|_| WAIT)?;
        self.master = progress;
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

fn run(
    mut camera: Option<CameraFeed>,
    source: Option<Source>,
    rx: mpsc::Receiver<Command>,
    shared: &Shared,
    mut processor: Mixer,
) -> Result<(), &'static str> {
    let mut pattern = camera.is_none().then(Pattern::new);
    let previews = picture::previews(shared.clone());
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
    let mut rehearsal = false;
    let mut simulate_movie_failure = false;
    let mut movie_error = None;
    let mut output: Option<Output> = None;
    let mut feed: Option<stream::Feed> = None;
    let mut video_error = None;
    let mut held = None;
    let mut missed = 0i64;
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
                    let pushed = queue.push(samples.clone());
                    if let Ok(drive) = pushed
                        && let Some(extra) = extras.as_mut()
                    {
                        extra.accepted(drive, 0, samples.len() / 2);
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
            let picture = if let Some(feed) = &mut camera {
                feed.poll()
            } else {
                Ok(pattern.as_mut().unwrap().frame(us))
            };
            match picture {
                Ok(Some(frame)) => {
                    // Preview needs a second JPEG decode. Give that CPU time
                    // back to the stream while there is queued audio.
                    if !feed.as_ref().is_some_and(stream::Feed::busy)
                        || last_preview.elapsed() >= Duration::from_millis(125)
                    {
                        match previews.try_send(frame.jpeg.clone()) {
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
                Ok(None) => (),
                Err(e) => video_error = Some(e),
            }
            if let Some(out) = &mut output
                && video_error.is_none()
                && (format.is_none() || !samples.is_empty())
            {
                // Replace only an outgoing frame, after the independent
                // preview tap. The prepared JPEG goes to both encoders.
                if let Some(frame) = &mut held
                    && let Some(card) = &shared.lock().unwrap().card
                {
                    frame.jpeg = card.clone();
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
                rehearsal = files.rehearsal;
                simulate_movie_failure = files.simulate_movie_failure;
                output = Some(Output::start(files.movie, shared.clone()));
                clock = Clock::default();
                started = Instant::now();
                held = None;
                missed = 0;
                if let Some(pattern) = &mut pattern {
                    pattern.reset()
                }
                let mut state = shared.lock().unwrap();
                state.status.recording = true;
                state.status.clear_levels();
                last_clip = None;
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
    drop(camera);
    drop(input);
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
        let (monitor, mut feed) = stream::Feed::start(Stream::Rehearsal, &take.dir, Some(format));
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
        let mut pattern = Pattern::new();
        let jpeg = pattern.frame(0).unwrap().jpeg;
        let (camera, tx) = CameraFeed::fixture();
        let mut s = Session::launch(Some(camera), Some(Source::Tone));
        tx.send(Frame {
            jpeg: jpeg.clone(),
            missed: 0,
        })
        .unwrap();
        wait(&s, Status::ready);
        assert!(s.folder().is_none());
        s.record(&temp_dir()).unwrap();
        wait(&s, Status::active);
        tx.send(Frame { jpeg, missed: 1 }).unwrap();
        wait(&s, |s| s.frames > 0);
        drop(tx);
        let lost = wait(&s, |s| s.video_error.is_some());
        assert_eq!(lost.video_error, Some(picture::LOST));
        let later = wait(&s, |s| s.milliseconds >= lost.milliseconds + 350);
        assert_eq!(later.frames, lost.frames);
        assert_eq!(later.dropped, 1);
        assert!(s.mark("Still singing").unwrap() >= 350);
        assert_eq!(s.master_status(), Some(MasterStatus::Writing));
        s.stop();
        let end = wait(&s, Status::finished);
        assert_eq!(end.error(), Some(picture::LOST));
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
    fn a_camera_that_never_opens_cannot_create_a_take() {
        let (camera, tx) = CameraFeed::fixture();
        drop(tx);
        let mut s = Session::launch(Some(camera), None);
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
}
