//! Additional channels from the same callback as the main pair. Each dry
//! channel has a separate, bounded writer. Neither it nor the blend can add
//! sound captured before the user pressed Record.
use crate::{ChannelRoute, Format, WavWriter};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
};

pub const STEMS: usize = 4;
pub(crate) type Extra = [f32; STEMS + 1];

/// Copy-safe, bounded operator label for a dry stem channel (up to 32 UTF-8 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StemName {
    bytes: [u8; 32],
    len: u8,
}

impl Default for StemName {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl StemName {
    pub const EMPTY: Self = Self {
        bytes: [0; 32],
        len: 0,
    };

    pub fn new(raw: &str) -> Result<Self, &'static str> {
        if raw
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return Err("Keep stem names single-line without control characters.");
        }
        let trimmed = raw.trim();
        if trimmed.len() > 32 {
            return Err("Keep stem names to 32 bytes or fewer.");
        }
        let mut bytes = [0u8; 32];
        bytes[..trimmed.len()].copy_from_slice(trimmed.as_bytes());
        Ok(Self {
            bytes,
            len: trimmed.len() as u8,
        })
    }

    /// Truncates/sanitises live typed UI input cleanly at a valid UTF-8 boundary.
    pub fn from_lossy(raw: &str) -> Self {
        let cleaned: String = raw
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
            .collect();
        let trimmed = cleaned.trim();
        let mut end = trimmed.len().min(32);
        while !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        let mut bytes = [0u8; 32];
        bytes[..end].copy_from_slice(&trimmed.as_bytes()[..end]);
        Self {
            bytes,
            len: end as u8,
        }
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn folder_slug(&self) -> String {
        let mut out = String::new();
        let mut prev_space = false;
        for ch in self.as_str().chars() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                out.push(ch);
                prev_space = false;
            } else if ch.is_whitespace() && !out.is_empty() && !prev_space {
                out.push(' ');
                prev_space = true;
            }
        }
        out.trim().to_owned()
    }
}

/// One-based input number and level relative to each side of the main mix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Audience {
    pub channel: u16,
    pub db: i8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tracks {
    /// One-based channels. Zero leaves the corresponding slot empty.
    pub dry: [u16; STEMS],
    pub dry_names: [StemName; STEMS],
    pub audience: Option<Audience>,
}

impl Tracks {
    pub fn active(self) -> bool {
        self.audience.is_some() || self.dry != [0; STEMS]
    }

    pub fn validate(self, route: ChannelRoute, channels: u16) -> Result<(), &'static str> {
        route.validate(channels)?;
        for (i, &channel) in self.dry.iter().enumerate() {
            if channel != 0 && (channel > channels || self.dry[..i].contains(&channel)) {
                return Err("Choose each available dry channel only once.");
            }
        }
        if let Some(mic) = self.audience {
            let (left, right) = route.zero_based();
            if mic.channel == 0
                || mic.channel > channels
                || [left, right].contains(&(mic.channel - 1))
            {
                return Err("Choose an audience microphone outside the main mix channels.");
            }
            if !(-30..=-6).contains(&mic.db) {
                return Err("Set the audience level between −30 and −6 dB.");
            }
        }
        Ok(())
    }

    /// Keep the selected stereo image. Scaling both terms by 1/(1+gain)
    /// leaves headroom even when the microphone and main pair peak together.
    pub(crate) fn blend(self, format: Format, samples: &mut [f32], extra: &[Extra]) -> bool {
        let Some(mic) = self.audience else {
            return false;
        };
        let gain = 10f32.powf(f32::from(mic.db) / 20.);
        let mut missing = false;
        for (pair, raw) in samples
            .chunks_exact_mut(usize::from(format.channels))
            .zip(extra)
        {
            let mut audience = raw[STEMS];
            if !audience.is_finite() {
                audience = 0.;
                missing = true;
            }
            for sample in pair {
                *sample = (sample.clamp(-1., 1.) + gain * audience.clamp(-1., 1.)) / (1. + gain);
            }
        }
        missing
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrackStatus {
    pub saved: usize,
    pub failed: usize,
    pub report_failed: bool,
}

struct Stem {
    channel: u16,
    slot: usize,
    label: StemName,
    folder: String,
    accepted: u64,
    written: Arc<AtomicU64>,
    tx: Option<SyncSender<Vec<f32>>>,
    worker: Option<JoinHandle<Result<(), &'static str>>>,
    stop_reason: Option<&'static str>,
}

impl Stem {
    #[cfg_attr(not(test), allow(dead_code))]
    fn name(channel: u16) -> String {
        format!("Dry channel {channel:02}")
    }

    fn folder_name(channel: u16, label: StemName) -> String {
        let slug = label.folder_slug();
        if slug.is_empty() {
            Self::name(channel)
        } else {
            format!("Dry {channel:02} - {slug}")
        }
    }

    fn start_when(
        parent: &Path,
        rate: u32,
        slot: usize,
        channel: u16,
        label: StemName,
        opening_slots: usize,
        before_open: impl FnOnce() + Send + 'static,
    ) -> Self {
        let folder = Self::folder_name(channel, label);
        let dir = parent.join(&folder);
        // Reserve the recorder's bounded opening items separately. Splitting
        // them at cue boundaries must not spend live callback capacity.
        let slots = (rate as usize * 2).div_ceil(32) + opening_slots;
        let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(slots);
        let written = Arc::new(AtomicU64::new(0));
        let progress = written.clone();
        let worker = thread::Builder::new()
            .name(format!("Studio dry {channel}"))
            .spawn(move || {
                before_open();
                crate::take::private_directory()
                    .create(&dir)
                    .map_err(|_| "dry_folder")?;
                let mut wav =
                    WavWriter::new(&dir, Format { rate, channels: 1 }).map_err(|_| "dry_open")?;
                for block in rx {
                    wav.write(&block).map_err(|_| "dry_write")?;
                    progress.store(wav.total, Relaxed);
                }
                wav.finish().map_err(|_| "dry_finalise")
            })
            .ok();
        Self {
            channel,
            slot,
            label,
            folder,
            accepted: 0,
            written,
            tx: worker.as_ref().map(|_| tx),
            stop_reason: worker.is_none().then_some("dry_worker_start"),
            worker,
        }
    }

    fn offer(&mut self, frames: &[Extra], rate: u32, opening_frames: u64) {
        let Some(tx) = &self.tx else { return };
        let end = self.accepted + frames.len() as u64;
        let limit = 2 * u64::from(rate);
        // A one-time prefix collected before the writer started, never
        // rolling credit. Once written, only actual live progress counts.
        let accounted = self.written.load(Relaxed).max(opening_frames.min(limit));
        if end.saturating_sub(accounted) > limit {
            self.stop("dry_backlog");
        } else if frames.iter().any(|f| !f[self.slot].is_finite()) {
            self.stop("invalid_input");
        } else {
            match tx.try_send(frames.iter().map(|f| f[self.slot]).collect()) {
                Ok(()) => self.accepted = end,
                Err(mpsc::TrySendError::Full(_)) => self.stop("dry_queue_full"),
                Err(mpsc::TrySendError::Disconnected(_)) => self.stop("dry_worker_stopped"),
            }
        }
    }

    fn stop(&mut self, reason: &'static str) {
        // Keep the first loss, even if more pressure follows or the whole
        // take is subsequently interrupted. Never resume a shortened file.
        self.stop_reason.get_or_insert(reason);
        self.tx = None;
    }
}

pub(crate) struct Writers {
    dir: PathBuf,
    route: ChannelRoute,
    tracks: Tracks,
    rate: u32,
    stems: Vec<Stem>,
}

impl Writers {
    pub fn start(dir: &Path, route: ChannelRoute, tracks: Tracks, rate: u32) -> Self {
        Self::start_with_reserve(dir, route, tracks, rate, 0)
    }

    pub(super) fn start_with_reserve(
        dir: &Path,
        route: ChannelRoute,
        tracks: Tracks,
        rate: u32,
        opening_slots: usize,
    ) -> Self {
        let stems = tracks
            .dry
            .iter()
            .enumerate()
            .filter(|(_, ch)| **ch != 0)
            .map(|(slot, &ch)| {
                Stem::start_when(
                    dir,
                    rate,
                    slot,
                    ch,
                    tracks.dry_names[slot],
                    opening_slots,
                    || {},
                )
            })
            .collect();
        Self {
            dir: dir.to_owned(),
            route,
            tracks,
            rate,
            stems,
        }
    }

    pub fn push(&mut self, frames: &[Extra], reason: Option<&'static str>, opening_frames: u64) {
        for stem in &mut self.stems {
            if let Some(reason) = reason {
                stem.stop(reason);
            } else {
                stem.offer(frames, self.rate, opening_frames);
            }
        }
    }

    pub(super) fn stop(&mut self, reason: &'static str) {
        for stem in &mut self.stems {
            stem.stop(reason);
        }
    }

    pub fn failed(&self) -> usize {
        self.stems
            .iter()
            .filter(|s| {
                s.stop_reason.is_some() || s.worker.as_ref().is_some_and(JoinHandle::is_finished)
            })
            .count()
    }

    /// Shutdown only, after both masters have finished. The input and all
    /// monitoring have stopped. At most two ring snapshots remain and we
    /// already have to join these workers. Do not charge this final drain
    /// against the live backlog or reopen a previously failed stem.
    pub(super) fn append_interrupted_tail(&mut self, frames: &[Extra]) {
        for stem in &mut self.stems {
            let Some(tx) = &stem.tx else { continue };
            if frames.len() > self.rate as usize * 2 {
                stem.stop("dry_backlog");
            } else if frames.iter().any(|f| !f[stem.slot].is_finite()) {
                stem.stop("invalid_input");
            } else if tx
                .send(frames.iter().map(|f| f[stem.slot]).collect())
                .is_err()
            {
                stem.stop("dry_worker_stopped");
            } else {
                stem.accepted += frames.len() as u64;
            }
        }
    }

    pub fn close(&mut self, clean: bool) {
        for stem in &mut self.stems {
            if clean {
                stem.tx = None;
            } else {
                stem.stop("recording_interrupted");
            }
        }
    }

    pub fn finish(self, mic_fault: bool) -> TrackStatus {
        self.finish_with_private_audio(mic_fault, None)
    }

    pub fn finish_with_private_audio(
        mut self,
        mic_fault: bool,
        private: Option<(u64, bool)>,
    ) -> TrackStatus {
        let mut status = TrackStatus::default();
        if !self.tracks.active() {
            return status;
        }
        let mut files = Vec::new();
        for stem in &mut self.stems {
            // A concrete worker failure explains a disconnected queue
            // more precisely. Never export device paths or OS error text.
            let writer_error = stem
                .worker
                .take()
                .and_then(|w| w.join().unwrap_or(Err("dry_worker_stopped")).err());
            let frames = stem.written.load(Relaxed);
            let reason = writer_error
                .or(stem.stop_reason)
                .or_else(|| (frames != stem.accepted).then_some("dry_short_write"))
                .or_else(|| (frames == 0).then_some("no_audio"));
            let mut file = serde_json::json!({
                "input": stem.channel, "folder": stem.folder,
                "frames": frames, "complete": reason.is_none()
            });
            if !stem.label.is_empty() {
                file["label"] = stem.label.as_str().into();
            }
            if let Some(reason) = reason {
                status.failed += 1;
                file["stop_reason"] = reason.into();
                file["accepted_frames"] = stem.accepted.into();
            } else {
                status.saved += 1;
            }
            files.push(file);
        }
        let mut report = serde_json::json!({
            "format": "studio-tracks-v1", "sample_rate": self.rate,
            "main_channels": self.route.channels_vec(),
            "audience": self.tracks.audience.map(|mic| serde_json::json!({
                "input": mic.channel, "relative_db": mic.db, "invalid_input": mic_fault,
                "mix": "(main + gain * audience) / (1 + gain)"
            })),
            "dry_tracks": files, "dry_backup": false, "pre_roll_frames": 0
        });
        if let Some((frames, complete)) = private {
            report["private_pre_roll"] = serde_json::json!({
                "folder": "Pre-roll", "expected_frames": frames, "complete": complete,
                "stereo_mix_only": true, "backup": false
            });
        }
        status.report_failed = crate::take::new_file(&self.dir.join("Channels.json"))
            .and_then(|mut out| {
                serde_json::to_writer_pretty(&mut out, &report)?;
                out.sync_all()
            })
            .is_err();
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CheckOptions, Input, PreRoll, Session, Status, pcm24};
    use std::{
        fs,
        time::{Duration, Instant},
    };

    const ROUTE: ChannelRoute = ChannelRoute::Pair { left: 1, right: 2 };
    const MIX: Tracks = Tracks {
        dry: [1, 4, 5, 6],
        dry_names: [StemName::EMPTY; STEMS],
        audience: Some(Audience {
            channel: 4,
            db: -20,
        }),
    };

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            Self(crate::take::unique_dir(&std::env::temp_dir(), "studio-tracks".into()).unwrap())
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn wait(session: &Session, ready: impl Fn(&Status) -> bool) -> Status {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let s = session.status();
            if ready(&s) {
                return s;
            }
            assert!(Instant::now() < deadline && !s.done, "{:?}", s.error);
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn six_channel_take_saves_exact_dry_stems_and_blends_only_the_main_after_consent() {
        let dir = Scratch::new();
        let (input, mut source) = Input::synthetic(48_000, 6, None).unwrap();
        let mut session = Session::check_synthetic(
            input,
            CheckOptions {
                route: None,
                preroll: PreRoll::Seconds15,
            },
        );
        source.push_f32(&[0.9; 6 * 800]);
        let initial = wait(&session, |s| s.preroll_frames == 800);
        assert_eq!(initial.tracks, Tracks::default());
        session.set_tracks(MIX).unwrap();
        let settings = wait(&session, |s| s.tracks == MIX);
        assert_eq!(settings.preroll_frames, 0);
        assert_eq!(settings.preroll, PreRoll::Off);
        assert!(session.set_preroll(PreRoll::Seconds60).is_err());
        source.push_f32(&[0.33; 6 * 100]);
        wait(&session, |s| s.track_peaks[0] > 0.);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
        session.record(dir.0.clone()).unwrap();
        wait(&session, |s| s.directory.is_some());
        assert!(session.set_tracks(Tracks::default()).is_err());
        let signal: Vec<_> = (0..4800)
            .flat_map(|i| {
                let x = (i as f32 / 4800.) - 0.5;
                [x, -x, 0.99, 0.25, -0.375, x * 0.5]
            })
            .collect();
        source.push_f32(&signal[..6000]);
        wait(&session, |s| s.frames == 1000);
        source.push_f32(&signal[6000..]);
        session.stop().unwrap();
        let result = wait(&session, |s| s.done);
        assert_eq!(result.error, None);
        assert_eq!(result.frames, 4800);
        assert_eq!(result.track_status.saved, STEMS);
        assert_eq!(result.track_status.failed, 0);
        let take = result.directory.unwrap();
        let check = |folder: &Path, samples: &[f32]| {
            let mut expected = vec![];
            pcm24(samples, &mut expected);
            let wav = fs::read(folder.join("Audio-001.wav")).unwrap();
            assert!(wav[60..] == expected);
        };
        for channel in MIX.dry {
            let raw: Vec<_> = signal
                .chunks_exact(6)
                .map(|f| f[usize::from(channel - 1)])
                .collect();
            check(&take.join(Stem::name(channel)), &raw);
        }
        let mix: Vec<_> = signal
            .chunks_exact(6)
            .flat_map(|f| [(f[0] + 0.025) / 1.1, (f[1] + 0.025) / 1.1])
            .collect();
        check(&take, &mix);
        assert!(!take.join(Stem::name(3)).exists());
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(take.join("Channels.json")).unwrap()).unwrap();
        assert_eq!(report["dry_backup"], false);
        assert!(report["dry_tracks"][2].get("stop_reason").is_none());
        assert_eq!(report["dry_tracks"][2]["frames"], 4800);
        assert_eq!(report["audience"]["input"], 4);
        assert_eq!(report["pre_roll_frames"], 0);
    }

    #[test]
    fn changing_routing_discards_queued_auxiliary_audio_and_clears_every_slot() {
        let (mut input, mut source) = Input::synthetic(48_000, 6, None).unwrap();
        input.set_tracks(MIX).unwrap();
        source.push_f32(&[0.2; 6]);
        input.set_route(ChannelRoute::mono(3).unwrap()).unwrap();
        source.push_f32(&[0., 0., -0.4, 0., 0., 0.]);
        let mut samples = vec![];
        input.read(&mut samples).unwrap();
        assert_eq!(samples, [-0.4]);
        assert!(input.extra.is_empty());
        let mut plan = Tracks::default();
        plan.dry[2] = 2;
        input.set_tracks(plan).unwrap();
        source.push_f32(&[0.4, 0.5, 0.6, 0.7, 0.8, 0.9]);
        input.read(&mut samples).unwrap();
        assert_eq!(input.extra, [[0., 0., 0.5, 0., 0.]]);
        assert_eq!(samples, [0.6]);
    }

    #[test]
    fn invalid_channel_choices_and_unsafe_mic_levels_are_rejected() {
        assert!(MIX.validate(ROUTE, 5).is_err());
        assert!(
            Tracks {
                dry: [1, 0, 1, 0],
                ..MIX
            }
            .validate(ROUTE, 6)
            .is_err()
        );
        for (channel, db) in [(0, -18), (1, -18), (2, -18), (7, -18), (4, -5), (4, -31)] {
            assert!(
                Tracks {
                    audience: Some(Audience { channel, db }),
                    ..MIX
                }
                .validate(ROUTE, 6)
                .is_err()
            );
        }
        let mono = Format {
            rate: 48000,
            channels: 1,
        };
        let mut samples = [1., 0.25];
        assert!(MIX.blend(mono, &mut samples, &[[1.; 5], [f32::NAN; 5]]));
        assert_eq!(samples[0], 1.);
        assert!(samples[1].is_finite());
    }

    #[test]
    fn dry_file_collision_and_nonfinite_input_spare_the_other_writers() {
        let dir = Scratch::new();
        let existing = dir.0.join(Stem::name(1));
        fs::write(&existing, "untouched").unwrap();
        let mut writers = Writers::start(&dir.0, ROUTE, MIX, 8000);
        writers.push(&[[0.25; 5]; 8], None, 0);
        writers.push(&[[0., f32::NAN, 0.25, 0.25, 0.]; 16], None, 0);
        writers.push(&[[0.25; 5]; 8], None, 0);
        writers.close(true);
        let status = writers.finish(false);
        assert_eq!(status.failed, 2);
        assert_eq!(status.saved, 2);
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.0.join("Channels.json")).unwrap()).unwrap();
        assert_eq!(report["dry_tracks"][0]["stop_reason"], "dry_folder");
        assert_eq!(report["dry_tracks"][1]["stop_reason"], "invalid_input");
        assert_eq!(report["dry_tracks"][1]["accepted_frames"], 8);
        assert!(report["dry_tracks"][2].get("stop_reason").is_none());
        assert_eq!(fs::read_to_string(existing).unwrap(), "untouched");
        let size = |ch| {
            fs::metadata(dir.0.join(Stem::name(ch)).join("Audio-001.wav"))
                .unwrap()
                .len()
        };
        assert_eq!(size(4), 60 + 8 * 3);
        assert_eq!(size(5), 60 + 32 * 3);
        assert_eq!(size(6), 60 + 32 * 3);
    }

    #[test]
    fn interrupted_take_keeps_every_accepted_dry_frame_without_claiming_completion() {
        let dir = Scratch::new();
        let mut writers = Writers::start(&dir.0, ROUTE, MIX, 8000);
        writers.push(&[[0.25; 5]; 113], None, 0);
        writers.close(false);
        let result = writers.finish(false);
        assert_eq!(result.failed, STEMS);
        assert_eq!(result.saved, 0);
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.0.join("Channels.json")).unwrap()).unwrap();
        for (i, channel) in MIX.dry.into_iter().enumerate() {
            let track = &report["dry_tracks"][i];
            assert_eq!(track["frames"], 113);
            assert_eq!(track["complete"], false);
            assert_eq!(track["stop_reason"], "recording_interrupted");
            let wav = fs::read(dir.0.join(Stem::name(channel)).join("Audio-001.wav")).unwrap();
            assert_eq!(wav.len(), 60 + 113 * 3 + 1);
            assert!(wav[60..399].chunks_exact(3).all(|s| s == [0, 0, 32]));
            assert_eq!(wav[399], 0);
        }
    }

    #[test]
    fn a_delayed_stem_can_keep_two_seconds_of_short_callbacks_then_seals_its_prefix() {
        for (block, overflow) in [(32, false), (64, true), (128, false)] {
            let dir = Scratch::new();
            let (release, hold) = mpsc::channel();
            let mut stem = Stem::start_when(&dir.0, 48000, 0, 1, StemName::EMPTY, 0, move || {
                hold.recv_timeout(Duration::from_secs(5)).unwrap()
            });
            let input = vec![[0.25; 5]; block];
            for _ in 0..96_000 / block {
                stem.offer(&input, 48_000, 0);
            }
            assert_eq!(stem.accepted, 96000);
            assert_eq!(stem.written.load(Relaxed), 0);
            assert!(stem.stop_reason.is_none());
            if overflow {
                stem.offer(&[[0.5; 5]], 48_000, 0);
                assert_eq!(stem.stop_reason, Some("dry_backlog"));
                stem.offer(&input, 48_000, 0);
                assert_eq!(stem.accepted, 96000);
            }
            drop(stem.tx.take());
            release.send(()).unwrap();
            stem.worker.take().unwrap().join().unwrap().unwrap();
            let wav = fs::read(dir.0.join(Stem::name(1)).join("Audio-001.wav")).unwrap();
            assert_eq!(wav.len(), 60 + 96_000 * 3);
            assert_eq!(
                u32::from_le_bytes(wav[56..60].try_into().unwrap()),
                96_000 * 3
            );
            assert!(wav[60..].chunks_exact(3).all(|frame| frame == [0, 0, 32]));
        }
    }

    #[test]
    fn a_slow_dry_open_discounts_only_the_original_prefix() {
        for (opening, credit) in [(15_600, 15_600), (16_000, u64::MAX)] {
            let dir = Scratch::new();
            let (release, hold) = mpsc::channel();
            let mut stem = Stem::start_when(&dir.0, 8000, 0, 1, StemName::EMPTY, 40, move || {
                hold.recv_timeout(Duration::from_secs(5)).unwrap()
            });
            let prefix = vec![[0.25; 5]; opening];
            for block in prefix.chunks(400) {
                stem.offer(block, 8000, credit);
            }
            // The worker is still at create/sync. Two seconds of genuine
            // live callbacks must fit in addition to the staged prefix.
            for _ in 0..500 {
                stem.offer(&[[0.5; 5]; 32], 8000, credit);
            }
            assert_eq!(stem.written.load(Relaxed), 0);
            assert_eq!(stem.accepted, (opening + 16_000) as u64);
            assert!(stem.stop_reason.is_none());
            stem.offer(&[[0.75; 5]], 8000, credit);
            assert_eq!(stem.stop_reason, Some("dry_backlog"));
            release.send(()).unwrap();
            stem.worker.take().unwrap().join().unwrap().unwrap();
            let wav = fs::read(dir.0.join(Stem::name(1)).join("Audio-001.wav")).unwrap();
            assert_eq!(wav.len(), 60 + (opening + 16_000) * 3);
            assert!(
                wav[60..60 + opening * 3]
                    .chunks_exact(3)
                    .all(|f| f == [0, 0, 32])
            );
            assert!(
                wav[60 + opening * 3..]
                    .chunks_exact(3)
                    .all(|f| f == [0, 0, 64])
            );
        }
    }

    #[test]
    fn pressure_or_an_oversized_block_stops_every_dry_file_at_the_prefix() {
        for pressure in [true, false] {
            let dir = Scratch::new();
            let mut writers = Writers::start(&dir.0, ROUTE, MIX, 8000);
            writers.push(&[[0.25; 5]; 8], None, 0);
            writers.push(
                &vec![[0.5; 5]; if pressure { 8 } else { 16_001 }],
                pressure.then_some("master_backlog"),
                0,
            );
            writers.push(&[[0.75; 5]; 8], None, 0);
            assert_eq!(writers.failed(), STEMS);
            writers.close(true);
            assert_eq!(writers.finish(false).failed, STEMS);
            let report: serde_json::Value =
                serde_json::from_slice(&fs::read(dir.0.join("Channels.json")).unwrap()).unwrap();
            assert_eq!(
                report["dry_tracks"][0]["stop_reason"],
                if pressure {
                    "master_backlog"
                } else {
                    "dry_backlog"
                }
            );
            assert_eq!(report["dry_tracks"][0]["accepted_frames"], 8);
            for channel in MIX.dry {
                let path = dir.0.join(Stem::name(channel)).join("Audio-001.wav");
                assert_eq!(fs::metadata(path).unwrap().len(), 60 + 8 * 3);
            }
        }
    }

    #[test]
    fn named_dry_stems_create_named_folders_and_record_labels_in_channels_json() {
        let dir = Scratch::new();
        let tracks = Tracks {
            dry: [1, 2, 0, 0],
            dry_names: [
                StemName::new("  Vocals  ").unwrap(),
                StemName::new("Room / Ambience").unwrap(),
                StemName::EMPTY,
                StemName::EMPTY,
            ],
            audience: None,
        };
        let mut writers = Writers::start(&dir.0, ROUTE, tracks, 8000);
        writers.push(&[[0.25; 5]; 8], None, 0);
        writers.close(true);
        let status = writers.finish(false);
        assert_eq!(status.saved, 2);
        assert!(
            dir.0
                .join("Dry 01 - Vocals")
                .join("Audio-001.wav")
                .is_file()
        );
        assert!(
            dir.0
                .join("Dry 02 - Room Ambience")
                .join("Audio-001.wav")
                .is_file()
        );
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.0.join("Channels.json")).unwrap()).unwrap();
        assert_eq!(report["dry_tracks"][0]["folder"], "Dry 01 - Vocals");
        assert_eq!(report["dry_tracks"][0]["label"], "Vocals");
        assert_eq!(report["dry_tracks"][1]["folder"], "Dry 02 - Room Ambience");
        assert_eq!(report["dry_tracks"][1]["label"], "Room / Ambience");
    }
}
