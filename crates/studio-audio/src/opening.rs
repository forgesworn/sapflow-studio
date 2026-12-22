//! Prepare the independent audio desk files off the capture and monitor
//! loop. Hold only post-Record frames and ordered cue commands here. The
//! explicitly enabled pre-roll is moved into the opener separately.
use super::{
    ActiveTake, BackupFolder, ChannelRoute, DISK, Format, PreRollBuffer, Status, Tracks, WavQueue,
    backup,
    take::{Take, TakeMeta},
    tracks::{Extra, Writers},
    update_progress_status,
};
use std::{
    path::PathBuf,
    sync::Mutex,
    thread::{self, JoinHandle},
};

const SLOW: &str =
    "WAV setup took too long. Recording interrupted. Check the drive and the end of the take.";
const OPEN: &str = "Cannot create the take. Choose a writable folder with free space.";
const MAX_ITEMS: usize = 1024;

#[cfg(test)]
use std::sync::mpsc;

#[cfg(test)]
pub(super) struct Gate {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

#[cfg(test)]
impl Gate {
    pub fn new() -> (Self, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, ack) = mpsc::channel();
        let (go, release) = mpsc::channel();
        (Gate { entered, release }, ack, go)
    }

    pub fn wait(self) -> Result<(), &'static str> {
        self.entered.send(()).map_err(|_| OPEN)?;
        self.release
            .recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| OPEN)
    }
}

pub(super) struct Setup {
    pub parent: PathBuf,
    pub backup: Option<BackupFolder>,
    pub format: Format,
    pub input_channels: u16,
    pub route: ChannelRoute,
    pub tone: bool,
    pub tracks: Tracks,
    pub preview: PreRollBuffer,
    #[cfg(test)]
    pub gate: Option<Gate>,
}

enum Item {
    Live(Vec<f32>, Vec<Extra>),
    Cue(String, String, Option<u64>),
}

pub(super) struct Opening {
    worker: JoinHandle<Result<(ActiveTake, PathBuf), &'static str>>,
    format: Format,
    frames: u64,
    items: Vec<Item>,
}

impl Setup {
    fn open(mut self) -> Result<(ActiveTake, PathBuf), &'static str> {
        #[cfg(test)]
        if let Some(gate) = self.gate {
            gate.wait()?;
        }
        let (spool, preroll_frames) = self.preview.take_spool();
        let meta = TakeMeta {
            input_channels: self.input_channels,
            route: Some(self.route),
            preroll: self.preview.preroll(),
            preroll_frames,
        };
        let main =
            Take::create_with_meta(&self.parent, self.format, self.tone, meta).map_err(|_| OPEN)?;
        let copy = if let Some(folder) = self.backup {
            let dir = folder.create(&main.wav.dir)?;
            Some(
                Take::with_log_meta(&dir, self.format, self.tone, meta)
                    .map_err(|_| backup::UNWRITABLE)?,
            )
        } else {
            None
        };
        let directory = main.wav.dir.clone();
        let (queue, progress) =
            WavQueue::start(main, self.format, self.tone, copy).map_err(|_| DISK)?;
        let writers = Writers::start_with_reserve(
            &directory,
            self.route,
            self.tracks,
            self.format.rate,
            MAX_ITEMS,
        );
        Ok((
            ActiveTake {
                opening_frames: 0,
                queue,
                progress,
                spool,
                writers,
            },
            directory,
        ))
    }
}

impl Opening {
    pub fn start(setup: Setup) -> Result<Self, &'static str> {
        let format = setup.format;
        let worker = thread::Builder::new()
            .name("Studio WAV setup".into())
            .spawn(move || setup.open())
            .map_err(|_| OPEN)?;
        Ok(Self {
            worker,
            format,
            frames: 0,
            items: vec![],
        })
    }

    pub fn ready(&self) -> bool {
        self.worker.is_finished()
    }

    pub fn stage(&mut self, samples: &[f32], extra: &[Extra]) -> Result<(), &'static str> {
        let width = usize::from(self.format.channels);
        let limit = 2 * u64::from(self.format.rate);
        let n = samples.len() / width;
        let kept = n.min((limit - self.frames) as usize);
        // Advance each writer's progress in at most 50 ms steps. Coalesce
        // short callbacks only inside a block, never across a cue.
        let block = self.format.rate as usize / 20;
        let mut start = 0;
        while start < kept {
            if !matches!(self.items.last(), Some(Item::Live(pcm, _)) if pcm.len() < block * width) {
                if self.items.len() >= MAX_ITEMS {
                    return Err(SLOW);
                }
                self.items.push(Item::Live(Vec::new(), Vec::new()));
            }
            let Some(Item::Live(pcm, dry)) = self.items.last_mut() else {
                unreachable!()
            };
            let end = kept.min(start + block - pcm.len() / width);
            pcm.extend_from_slice(&samples[start * width..end * width]);
            if !extra.is_empty() {
                dry.extend_from_slice(&extra[start..end]);
            }
            self.frames += (end - start) as u64;
            start = end;
        }
        if kept == n { Ok(()) } else { Err(SLOW) }
    }

    pub fn cue(
        &mut self,
        title: String,
        scene: String,
        obs_ms: Option<u64>,
    ) -> Result<(), &'static str> {
        if self.items.len() >= MAX_ITEMS {
            return Err(SLOW);
        }
        self.items.push(Item::Cue(title, scene, obs_ms));
        Ok(())
    }

    /// During capture call only after ready(). Stop waits here after muting
    /// headphones and dropping the input. Install the take before flushing
    /// so even a rejected block goes through normal interrupted close.
    pub fn activate(
        self,
        take: &mut Option<ActiveTake>,
        shared: &Mutex<Status>,
    ) -> Result<(), &'static str> {
        let (active, directory) = self.worker.join().map_err(|_| OPEN)??;
        let active = take.insert(active);
        active.opening_frames = self.frames;
        shared.lock().unwrap().directory = Some(directory);
        active
            .spool
            .flush(&mut active.queue, &active.progress, false)?;
        for item in self.items {
            match item {
                Item::Live(samples, dry) => active.push(samples, &dry)?,
                Item::Cue(title, scene, obs_ms) => active.cue(title, scene, obs_ms)?,
            }
        }
        update_progress_status(
            &mut shared.lock().unwrap(),
            &active.progress,
            active.spool.queued_frames(),
            self.format,
        );
        Ok(())
    }
}

impl ActiveTake {
    pub(super) fn push_master(&mut self, samples: Vec<f32>) -> Result<(), &'static str> {
        self.spool
            .push_live(samples, &mut self.queue, &self.progress)
            .inspect_err(|_| {
                // A rejected block never reaches the dry writers. Record
                // the master's fault before a later generic close can mask it.
                self.writers.stop(
                    self.queue
                        .dry_stop_after(self.opening_frames)
                        .unwrap_or("master_failed"),
                );
            })
    }

    pub(super) fn push(&mut self, samples: Vec<f32>, extra: &[Extra]) -> Result<(), &'static str> {
        // A large incoming block does not by itself mean a slow drive.
        let reason = if extra.is_empty() {
            None
        } else {
            self.queue.dry_stop_after(self.opening_frames)
        };
        self.push_master(samples)?;
        if !extra.is_empty() {
            self.writers.push(extra, reason, self.opening_frames);
        }
        Ok(())
    }

    pub(super) fn cue(
        &mut self,
        title: String,
        scene: String,
        obs_ms: Option<u64>,
    ) -> Result<(), &'static str> {
        self.spool
            .push_cue(title, scene, obs_ms, &mut self.queue, &self.progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ChannelRoute, CheckOptions, Command, Input, PreRoll, Session, input::SyntheticSource, pcm24,
    };
    use std::{
        fs,
        path::Path,
        time::{Duration, Instant},
    };

    const LIMIT: Duration = Duration::from_secs(5);
    const MIX: Tracks = Tracks {
        dry: [3, 0, 0, 0],
        dry_names: [crate::StemName::EMPTY; crate::STEMS],
        audience: None,
    };

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            Self(
                crate::take::unique_dir(&std::env::temp_dir(), "studio-opening".to_owned())
                    .unwrap(),
            )
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn wait(session: &Session, ready: impl Fn(&Status) -> bool) -> Status {
        let end = Instant::now() + LIMIT;
        loop {
            let status = session.status();
            if ready(&status) {
                return status;
            }
            assert!(!status.done && Instant::now() < end, "{:?}", status.error);
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn pcm(dir: &Path, expected: &[f32]) {
        let bytes = fs::read(dir.join("Audio-001.wav")).unwrap();
        let mut raw = vec![];
        pcm24(expected, &mut raw);
        assert_eq!(
            u32::from_le_bytes(bytes[56..60].try_into().unwrap()) as usize,
            raw.len()
        );
        assert_eq!(bytes.len(), 60 + raw.len().next_multiple_of(2));
        assert!(bytes[60..60 + raw.len()] == raw);
    }

    fn cues(dir: &Path) -> Vec<serde_json::Value> {
        fs::read_to_string(dir.join("Cues.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn ready_session(dry: bool) -> (Session, SyntheticSource) {
        let (input, mut source) = Input::synthetic(8000, 3, None).unwrap();
        let mut session = Session::check_synthetic(
            input,
            CheckOptions {
                route: None,
                preroll: PreRoll::Seconds15,
            },
        );
        source.push_f32(&[0.125; 3 * 80]);
        wait(&session, |s| s.preroll_frames == 80);
        if dry {
            session.set_tracks(MIX).unwrap();
            wait(&session, |s| s.tracks == MIX && s.preroll_frames == 0);
            source.push_f32(&[0.125; 3 * 160]);
            wait(&session, |s| s.track_peaks[0] > 0.);
        }
        (session, source)
    }

    fn hold_open(session: &mut Session, dir: &Scratch) -> mpsc::Sender<()> {
        let (gate, ready, go) = Gate::new();
        session.commands.try_send(Command::HoldOpen(gate)).unwrap();
        session.record(dir.0.clone()).unwrap();
        ready.recv_timeout(LIMIT).unwrap();
        go
    }

    #[test]
    fn opening_does_not_stall_capture_and_stop_drains_every_frame_and_cue() {
        let dir = Scratch::new();
        let (mut session, mut source) = ready_session(true);
        let release = hold_open(&mut session, &dir);
        let first = [0.25, -0.25, 0.375];
        let next = [0.5, -0.5, -0.625];
        source.push_f32(&first.repeat(9000));
        let s = wait(&session, |s| s.track_peaks[0] >= 0.375);
        assert!(s.directory.is_none() && s.preroll_frames == 0);
        session.cue("Between blocks", "Mix", None).unwrap();
        // Wait for the cue before sending the next input callback.
        let (gate, ack, go) = Gate::new();
        session.commands.try_send(Command::Pause(gate)).unwrap();
        ack.recv_timeout(LIMIT).unwrap();
        source.push_f32(&next.repeat(1600));
        go.send(()).unwrap();
        let s = wait(&session, |s| s.track_peaks[0] >= 0.625);
        assert!(s.directory.is_none());
        session.stop().unwrap();
        release.send(()).unwrap();
        let end = wait(&session, |s| s.done);
        assert_eq!(end.error, None);
        assert_eq!(end.frames, 10600);
        assert_eq!(end.track_status.saved, 1);
        let path = end.directory.unwrap();
        pcm(
            &path,
            &[first[..2].repeat(9000), next[..2].repeat(1600)].concat(),
        );
        pcm(
            &path.join("Dry channel 03"),
            &[vec![0.375; 9000], vec![-0.625; 1600]].concat(),
        );
        let log = cues(&path);
        assert_eq!(log.len(), 3);
        assert_eq!(log[1]["event"], "cue");
        assert_eq!(log[1]["frame"], 9000);
        assert_eq!(log[2]["event"], "stop");
    }

    fn dry_opening(dir: &Scratch) -> Opening {
        let format = Format {
            rate: 8000,
            channels: 2,
        };
        Opening::start(Setup {
            parent: dir.0.clone(),
            backup: None,
            format,
            input_channels: 3,
            route: ChannelRoute::pair(1, 2).unwrap(),
            tone: true,
            tracks: MIX,
            preview: PreRollBuffer::new(format, PreRoll::Off),
            gate: None,
        })
        .unwrap()
    }

    #[test]
    fn a_long_opening_is_split_for_writer_progress_without_moving_a_cue() {
        let dir = Scratch::new();
        let mut opening = dry_opening(&dir);
        let extra = vec![[0.5; 5]; 15600];
        opening.stage(&[0.25; 202], &extra[..101]).unwrap();
        opening
            .stage(&vec![0.25; 30_800], &extra[..15_400])
            .unwrap();
        opening
            .cue("First line".into(), "Stage".into(), None)
            .unwrap();
        opening.stage(&[0.25; 198], &extra[..99]).unwrap();
        let mut seen = 0;
        for item in &opening.items {
            match item {
                Item::Live(pcm, dry) => {
                    assert_eq!(pcm.len(), dry.len() * 2);
                    assert!((1..=400).contains(&dry.len()));
                    seen += dry.len();
                }
                Item::Cue(..) => assert_eq!(seen, 15_501),
            }
        }
        assert_eq!(seen, 15_600);
        assert_eq!(opening.frames, 15_600);
        let shared = Mutex::new(Status::default());
        let mut take = None;
        opening.activate(&mut take, &shared).unwrap();
        let mut take = take.unwrap();
        // 1.95 s of setup plus the first 51 ms live block crosses 2 s.
        take.push(vec![0.375; 2 * 408], &[[0.75; 5]; 408]).unwrap();
        take.writers.close(true);
        take.queue.close(true);
        assert_eq!(take.progress.wait().0, Ok(16_008));
        assert_eq!(take.writers.finish(false).saved, 1);
        let path = shared.into_inner().unwrap().directory.unwrap();
        pcm(&path, &[vec![0.25; 31_200], vec![0.375; 816]].concat());
        pcm(
            &path.join("Dry channel 03"),
            &[vec![0.5; 15_600], vec![0.75; 408]].concat(),
        );
        assert_eq!(cues(&path)[1]["frame"], 15_501);
    }

    #[test]
    fn a_rejected_master_block_preserves_the_dry_prefix_and_reports_the_actual_fault() {
        let dir = Scratch::new();
        let shared = Mutex::new(Status::default());
        let mut take = None;
        dry_opening(&dir).activate(&mut take, &shared).unwrap();
        let mut take = take.unwrap();
        take.push(vec![0.25; 64], &[[0.5; 5]; 32]).unwrap();
        // More than the entire WAV allowance, regardless of worker progress.
        let frames = 30 * 8000 + 1;
        assert!(
            take.push(vec![0.25; 2 * frames], &vec![[0.5; 5]; frames])
                .is_err()
        );
        take.writers.close(false);
        take.queue.close(false);
        assert!(take.progress.wait().0.is_err());
        assert_eq!(take.writers.finish(false).failed, 1);
        let path = shared.into_inner().unwrap().directory.unwrap();
        pcm(&path.join("Dry channel 03"), &[0.5; 32]);
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("Channels.json")).unwrap()).unwrap();
        assert_eq!(report["dry_tracks"][0]["stop_reason"], "master_overflow");
        assert_eq!(report["dry_tracks"][0]["accepted_frames"], 32);
    }

    #[test]
    fn a_disconnect_during_a_read_saves_both_snapshots_and_preserves_the_input_error() {
        for during_open in [false, true] {
            let dir = Scratch::new();
            let (mut session, mut source) = ready_session(true);
            let release = hold_open(&mut session, &dir);
            if !during_open {
                release.send(()).unwrap();
                wait(&session, |s| s.directory.is_some());
            }
            let (race, drained, finish) = Gate::new();
            session
                .commands
                .try_send(Command::PauseAfterRead(race))
                .unwrap();
            let (pause, paused, read) = Gate::new();
            session.commands.try_send(Command::Pause(pause)).unwrap();
            paused.recv_timeout(LIMIT).unwrap();
            source.push_f32(&[0.25, -0.25, 0.5].repeat(12_000));
            read.send(()).unwrap();
            drained.recv_timeout(LIMIT).unwrap();
            // Another 600 ms can enter the newly freed slots, then the
            // input fails. Neither snapshot alone exceeds the ring limit.
            source.push_f32(&[-0.75, 0.75, -0.125].repeat(4800));
            source.push_f32(&[f32::NAN, 0., 0.]);
            source.push_f32(&[0.9; 3 * 96]);
            session.stop().unwrap();
            finish.send(()).unwrap();
            if during_open {
                wait(&session, |s| s.error.is_some());
                release.send(()).unwrap();
            }
            let end = wait(&session, |s| s.done);
            assert!(
                end.error
                    .is_some_and(|e| e.starts_with("Audio interrupted"))
            );
            assert_eq!(end.frames, 16_800);
            assert_eq!(end.track_status.failed, 1);
            let path = end.directory.unwrap();
            pcm(
                &path,
                &[[0.25, -0.25].repeat(12_000), [-0.75, 0.75].repeat(4800)].concat(),
            );
            pcm(
                &path.join("Dry channel 03"),
                &[vec![0.5; 12_000], vec![-0.125; 4800]].concat(),
            );
            assert_eq!(cues(&path).last().unwrap()["event"], "interrupted");
            let report: serde_json::Value =
                serde_json::from_slice(&fs::read(path.join("Channels.json")).unwrap()).unwrap();
            assert_eq!(report["dry_tracks"][0]["complete"], false);
            assert_eq!(report["dry_tracks"][0]["frames"], 16_800);
            assert_eq!(report["dry_tracks"][0]["stop_reason"], "input_interrupted");
        }
    }

    #[test]
    fn interrupted_input_keeps_its_valid_tail_and_marks_master_and_dry_incomplete() {
        for during_open in [false, true] {
            let dir = Scratch::new();
            let (mut session, mut source) = ready_session(true);
            let release = hold_open(&mut session, &dir);
            if !during_open {
                release.send(()).unwrap();
                wait(&session, |s| s.directory.is_some());
            }
            // Pause only this synthetic consumer while filling its ring.
            let (gate, ack, tx) = Gate::new();
            session.commands.try_send(Command::Pause(gate)).unwrap();
            ack.recv_timeout(LIMIT).unwrap();
            let mut signal = [0.25, -0.25, 0.5].repeat(811);
            signal.extend([f32::NAN, 0.8, -0.9]);
            signal.extend([0.9; 3 * 30]);
            source.push_f32(&signal);
            let _ = tx.send(());
            if during_open {
                wait(&session, |s| s.error.is_some());
                release.send(()).unwrap();
            }
            let end = wait(&session, |s| s.done);
            assert!(end.error.is_some_and(|e| e.contains("interrupted")));
            assert_eq!(end.frames, 811);
            assert_eq!(end.track_status.failed, 1);
            let path = end.directory.unwrap();
            pcm(&path, &[0.25, -0.25].repeat(811));
            pcm(&path.join("Dry channel 03"), &[0.5; 811]);
            let log = cues(&path);
            assert_eq!(log.last().unwrap()["event"], "interrupted");
            let report: serde_json::Value =
                serde_json::from_slice(&fs::read(path.join("Channels.json")).unwrap()).unwrap();
            assert_eq!(report["dry_tracks"][0]["complete"], false);
            assert_eq!(report["dry_tracks"][0]["frames"], 811);
        }
    }

    #[test]
    fn stalled_setup_is_bounded_and_only_explicit_lead_in_precedes_the_live_prefix() {
        let dir = Scratch::new();
        let (mut session, mut source) = ready_session(false);
        let release = hold_open(&mut session, &dir);
        source.push_f32(&[0.25, -0.25, 0.5].repeat(9000));
        wait(&session, |s| s.peaks[0] >= 0.25);
        source.push_f32(&[0.5, -0.5, -0.125].repeat(7100));
        wait(&session, |s| s.error == Some(SLOW));
        release.send(()).unwrap();
        let end = wait(&session, |s| s.done);
        assert_eq!(end.error, Some(SLOW));
        assert_eq!(end.frames, 16080);
        let path = end.directory.unwrap();
        pcm(
            &path,
            &[
                vec![0.125; 160],
                [0.25, -0.25].repeat(9000),
                [0.5, -0.5].repeat(7000),
            ]
            .concat(),
        );
        assert_eq!(cues(&path).last().unwrap()["event"], "interrupted");
    }

    #[test]
    fn changed_lead_in_before_record_rejects_the_stale_request() {
        let dir = Scratch::new();
        let (session, _source) = ready_session(false);
        session
            .commands
            .try_send(Command::Record(
                dir.0.clone(),
                None,
                Tracks::default(),
                PreRoll::Off,
                Some(ChannelRoute::Pair { left: 1, right: 2 }),
            ))
            .unwrap();
        let end = wait(&session, |s| s.done);
        assert!(end.error.is_some() && end.directory.is_none());
        assert!(fs::read_dir(&dir.0).unwrap().next().is_none());
    }
}
