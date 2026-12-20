//! Additional channels from the same callback as the main pair. Each dry
//! channel has a separate, bounded writer. Neither it nor the blend can add
//! sound captured before the user pressed Record.
use crate::{ChannelRoute, Format, WavWriter};
use std::{
    io,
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
    accepted: u64,
    written: Arc<AtomicU64>,
    tx: Option<SyncSender<Vec<f32>>>,
    worker: Option<JoinHandle<io::Result<()>>>,
    failed: bool,
}

impl Stem {
    fn name(channel: u16) -> String {
        format!("Dry channel {channel:02}")
    }

    fn start(parent: &Path, rate: u32, slot: usize, channel: u16) -> Self {
        Self::start_when(parent, rate, slot, channel, || {})
    }

    fn start_when(
        parent: &Path,
        rate: u32,
        slot: usize,
        channel: u16,
        before_open: impl FnOnce() + Send + 'static,
    ) -> Self {
        let dir = parent.join(Self::name(channel));
        // Two seconds even at 32 frames per callback. The separate PCM
        // limit in offer still caps large blocks at exactly two seconds.
        let (tx, rx) = mpsc::sync_channel::<Vec<f32>>((rate as usize * 2).div_ceil(32));
        let written = Arc::new(AtomicU64::new(0));
        let progress = written.clone();
        let worker = thread::Builder::new()
            .name(format!("Studio dry {channel}"))
            .spawn(move || {
                before_open();
                crate::take::private_directory().create(&dir)?;
                let mut wav = WavWriter::new(&dir, Format { rate, channels: 1 })?;
                for block in rx {
                    wav.write(&block)?;
                    progress.store(wav.total, Relaxed);
                }
                wav.finish()
            })
            .ok();
        Self {
            channel,
            slot,
            accepted: 0,
            written,
            tx: worker.as_ref().map(|_| tx),
            failed: worker.is_none(),
            worker,
        }
    }

    fn offer(&mut self, frames: &[Extra], rate: u32) {
        let Some(tx) = &self.tx else { return };
        let end = self.accepted + frames.len() as u64;
        if end.saturating_sub(self.written.load(Relaxed)) > 2 * u64::from(rate)
            || frames.iter().any(|f| !f[self.slot].is_finite())
            || tx
                .try_send(frames.iter().map(|f| f[self.slot]).collect())
                .is_err()
        {
            // A short file keeps its original clock. Never resume after loss.
            self.failed = true;
            self.tx = None;
        } else {
            self.accepted = end;
        }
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
        let stems = tracks
            .dry
            .iter()
            .enumerate()
            .filter(|(_, ch)| **ch != 0)
            .map(|(slot, &ch)| Stem::start(dir, rate, slot, ch))
            .collect();
        Self {
            dir: dir.to_owned(),
            route,
            tracks,
            rate,
            stems,
        }
    }

    pub fn push(&mut self, frames: &[Extra], protect_master: bool) {
        for stem in &mut self.stems {
            if protect_master {
                stem.failed = true;
                stem.tx = None;
            } else {
                stem.offer(frames, self.rate);
            }
        }
    }

    pub fn failed(&self) -> usize {
        self.stems
            .iter()
            .filter(|s| s.failed || s.worker.as_ref().is_some_and(JoinHandle::is_finished))
            .count()
    }

    pub fn close(&mut self, clean: bool) {
        for stem in &mut self.stems {
            stem.failed |= !clean;
            stem.tx = None;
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
            let clean = stem
                .worker
                .take()
                .is_some_and(|w| matches!(w.join(), Ok(Ok(()))));
            let frames = stem.written.load(Relaxed);
            let complete = clean && !stem.failed && frames > 0 && frames == stem.accepted;
            if complete {
                status.saved += 1;
            } else {
                status.failed += 1;
            }
            files.push(serde_json::json!({
                "input": stem.channel, "folder": Stem::name(stem.channel),
                "frames": frames, "complete": complete
            }));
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
        writers.push(&[[0.25; 5]; 8], false);
        writers.push(&[[0., f32::NAN, 0.25, 0.25, 0.]; 16], false);
        writers.push(&[[0.25; 5]; 8], false);
        writers.close(true);
        let status = writers.finish(false);
        assert_eq!(status.failed, 2);
        assert_eq!(status.saved, 2);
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
        writers.push(&[[0.25; 5]; 113], false);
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
            let mut stem = Stem::start_when(&dir.0, 48000, 0, 1, move || {
                hold.recv_timeout(Duration::from_secs(5)).unwrap()
            });
            let input = vec![[0.25; 5]; block];
            for _ in 0..96_000 / block {
                stem.offer(&input, 48_000);
            }
            assert_eq!(stem.accepted, 96000);
            assert_eq!(stem.written.load(Relaxed), 0);
            assert!(!stem.failed);
            if overflow {
                stem.offer(&[[0.5; 5]], 48_000);
                assert!(stem.failed);
                stem.offer(&input, 48_000);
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
    fn pressure_or_an_oversized_block_stops_every_dry_file_at_the_prefix() {
        for pressure in [true, false] {
            let dir = Scratch::new();
            let mut writers = Writers::start(&dir.0, ROUTE, MIX, 8000);
            writers.push(&[[0.25; 5]; 8], false);
            writers.push(&vec![[0.5; 5]; if pressure { 8 } else { 16_001 }], pressure);
            writers.push(&[[0.75; 5]; 8], false);
            assert_eq!(writers.failed(), STEMS);
            writers.close(true);
            assert_eq!(writers.finish(false).failed, STEMS);
            for channel in MIX.dry {
                let path = dir.0.join(Stem::name(channel)).join("Audio-001.wav");
                assert_eq!(fs::metadata(path).unwrap().len(), 60 + 8 * 3);
            }
        }
    }
}
