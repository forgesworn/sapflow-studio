//! A single producer queues whole blocks and ordered cues. Only the writer
//! touches the files. Stop drains accepted blocks before reporting completion.
use crate::{Alerts, Drive, Format, Measurements, drive, measurement::Meter, take::Take};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    thread,
};

const SECONDS: u64 = 30;
const UNKNOWN: u64 = u64::MAX;
pub(crate) const DISK: &str = "WAV incomplete. Check free space and recover the last part.";
const FULL: &str = "WAV buffer full. Check the drive and the end of the recording.";

enum Item {
    Samples(Vec<f32>),
    Cue(String, String, Option<u64>),
}

#[derive(Default)]
struct State {
    queued: AtomicU64,
    written: AtomicU64,
    low: AtomicU64,
    clean: AtomicBool,
    overflow: AtomicBool,
    cue_error: AtomicBool,
    alerts: Mutex<Alerts>,
    measurements: Mutex<Measurements>,
    result: OnceLock<Result<u64, &'static str>>,
}

#[derive(Clone, Debug)]
pub struct BackupStatus {
    pub directory: PathBuf,
    pub frames: u64,
    pub drive: Drive,
    pub result: Option<Result<u64, &'static str>>,
    pub clean: bool,
    pub cue_error: bool,
    /// The WAV result and the video capture clock are separate evidence.
    pub check_timing: bool,
}

impl BackupStatus {
    pub fn failed(&self) -> bool {
        self.drive.overflow || matches!(self.result, Some(Err(_)))
    }

    pub fn saved(&self) -> bool {
        self.clean && matches!(self.result, Some(Ok(n)) if n > 0)
    }
}

pub struct WavProgress {
    backup: Option<Box<WavProgress>>,
    directory: PathBuf,
    state: Arc<State>,
    rate: u64,
    worker: thread::JoinHandle<()>,
}

impl WavProgress {
    pub fn backup(&self) -> Option<BackupStatus> {
        let b = self.backup.as_ref()?;
        Some(BackupStatus {
            directory: b.directory.clone(),
            frames: b.frames(),
            drive: b.drive(),
            result: b.result(),
            clean: b.clean(),
            cue_error: b.state.cue_error.load(Relaxed),
            check_timing: false,
        })
    }

    pub fn finished(&self) -> bool {
        self.worker.is_finished() && self.backup.as_ref().is_none_or(|b| b.worker.is_finished())
    }

    pub fn failed(&self) -> bool {
        self.state.overflow.load(Relaxed) || matches!(self.result(), Some(Err(_)))
    }

    pub fn frames(&self) -> u64 {
        if self.failed()
            && let Some(b) = &self.backup
        {
            return b.state.written.load(Relaxed);
        }
        self.state.written.load(Relaxed)
    }

    pub fn alerts(&self) -> Alerts {
        if self.failed()
            && let Some(b) = &self.backup
        {
            return *b.state.alerts.lock().unwrap();
        }
        *self.state.alerts.lock().unwrap()
    }

    /// Follow the same surviving WAV as the frame counter and quiet alerts.
    pub fn measurements(&self) -> Measurements {
        if self.failed()
            && let Some(b) = &self.backup
        {
            return b.measurements();
        }
        *self.state.measurements.lock().unwrap()
    }

    pub fn drive(&self) -> Drive {
        self.state.drive(self.rate)
    }

    pub fn result(&self) -> Option<Result<u64, &'static str>> {
        if self.worker.is_finished() {
            Some(self.state.result.get().copied().unwrap_or(Err(DISK)))
        } else {
            None
        }
    }

    pub fn clean(&self) -> bool {
        self.state.clean.load(Relaxed)
    }

    pub(crate) fn wait(mut self) -> (Result<u64, &'static str>, Alerts, bool) {
        if let Some(b) = self.backup.take() {
            let _ = b.worker.join();
        }
        let _ = self.worker.join();
        (
            self.state.result.get().copied().unwrap_or(Err(DISK)),
            *self.state.alerts.lock().unwrap(),
            self.state.cue_error.load(Relaxed),
        )
    }
}

impl State {
    fn drive(&self, rate: u64) -> Drive {
        let pending = self
            .queued
            .load(Relaxed)
            .saturating_sub(self.written.load(Relaxed));
        let low = self.low.load(Relaxed);
        let overflow = self.overflow.load(Relaxed);
        Drive {
            overflow,
            failed: overflow || self.result.get().is_some_and(Result::is_err),
            pending_ms: if self.result.get().is_some() {
                0
            } else {
                pending * 1000 / rate
            },
            low_seconds: (low != UNKNOWN).then(|| low.saturating_sub(pending.div_ceil(rate))),
        }
    }
}

pub struct WavQueue {
    backup: Option<Box<WavQueue>>,
    tx: Option<mpsc::SyncSender<Item>>,
    state: Arc<State>,
    format: Format,
    total: u64,
}

impl WavQueue {
    pub fn camera(dir: &Path, format: Format, generated: bool) -> io::Result<(Self, WavProgress)> {
        Self::start(Take::camera(dir, format)?, format, generated, None)
    }

    pub fn camera_with_backup(
        dir: &Path,
        format: Format,
        generated: bool,
        backup: Option<&Path>,
    ) -> Result<(Self, WavProgress), &'static str> {
        let copy = backup
            .map(|d| Take::camera(d, format))
            .transpose()
            .map_err(|_| crate::backup::UNWRITABLE)?;
        Self::start(
            Take::camera(dir, format).map_err(|_| DISK)?,
            format,
            generated,
            copy,
        )
        .map_err(|_| DISK)
    }

    pub(crate) fn start(
        take: Take,
        format: Format,
        generated: bool,
        backup: Option<Take>,
    ) -> io::Result<(Self, WavProgress)> {
        let (mut queue, mut progress) = Self::spawn(take, format, generated, "STUDIO_TEST_DRIVE")?;
        if let Some(copy) = backup {
            let (second, observer) = Self::spawn(copy, format, generated, "STUDIO_TEST_BACKUP")?;
            queue.backup = Some(Box::new(second));
            progress.backup = Some(Box::new(observer));
        }
        Ok((queue, progress))
    }

    fn spawn(
        take: Take,
        format: Format,
        generated: bool,
        variable: &str,
    ) -> io::Result<(Self, WavProgress)> {
        let directory = take.wav.dir.clone();
        // Secondary bound for unusually short blocks and excessive cue input.
        let (tx, rx) = mpsc::sync_channel(8192);
        let state = Arc::new(State {
            low: AtomicU64::new(UNKNOWN),
            ..Default::default()
        });
        let writer = state.clone();
        let fixture = generated.then(|| std::env::var(variable).ok()).flatten();
        let worker = thread::Builder::new()
            .name("Studio WAV".into())
            .spawn(move || {
                let result = write(take, format, &writer, rx, fixture.as_deref());
                _ = writer.result.set(result);
            })?;
        let progress = WavProgress {
            backup: None,
            directory,
            state: state.clone(),
            rate: u64::from(format.rate),
            worker,
        };
        Ok((
            Self {
                backup: None,
                tx: Some(tx),
                state,
                format,
                total: 0,
            },
            progress,
        ))
    }

    /// A burst collected before either writer existed is not evidence of
    /// a slow writer, even when split by cues. Keep the full space, failure
    /// and overflow checks. Only discount those initial frames for backlog.
    pub(crate) fn dry_stop_after(&self, opening_frames: u64) -> Option<&'static str> {
        let rate = u64::from(self.format.rate);
        let mut drive = self.state.drive(rate);
        let live_ms = self.total.saturating_sub(opening_frames.min(2 * rate)) * 1000 / rate;
        drive.pending_ms = drive.pending_ms.min(live_ms);
        drive.dry_stop_reason()
    }

    pub fn push(&mut self, samples: Vec<f32>) -> Result<Drive, &'static str> {
        // Both sinks see the same immutable block. Only pressure on the
        // primary may retire video. Keep accepting audio while either lives.
        let second = self
            .backup
            .as_mut()
            .is_some_and(|b| b.tx.is_some() && b.offer(samples.clone()).is_ok());
        match self.offer(samples) {
            // Do not spend the failed drive's remaining bandwidth on dry
            // channels. Its pressure must never retire a healthy backup.
            Err(_) if second => Ok(Drive {
                failed: true,
                low_seconds: self.state.drive(u64::from(self.format.rate)).low_seconds,
                ..Drive::default()
            }),
            result => result,
        }
    }

    fn offer(&mut self, samples: Vec<f32>) -> Result<Drive, &'static str> {
        let Some(tx) = &self.tx else {
            return Err(if self.state.overflow.load(Relaxed) {
                FULL
            } else {
                DISK
            });
        };
        let channels = usize::from(self.format.channels);
        let rate = u64::from(self.format.rate);
        let end = self.total + (samples.len() / channels) as u64;
        if !samples.len().is_multiple_of(channels)
            || end - self.state.written.load(Relaxed) > SECONDS * rate
        {
            self.state.overflow.store(true, Relaxed);
            self.tx = None;
            return Err(FULL);
        }
        match tx.try_send(Item::Samples(samples)) {
            Ok(()) => {
                self.total = end;
                self.state.queued.store(end, Relaxed);
                Ok(self.state.drive(rate))
            }
            Err(mpsc::TrySendError::Full(_)) => {
                self.state.overflow.store(true, Relaxed);
                self.tx = None;
                Err(FULL)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.tx = None;
                Err(DISK)
            }
        }
    }

    pub(crate) fn cue(&self, title: String, scene: String, obs_ms: Option<u64>) {
        if let Some(b) = &self.backup {
            b.cue(title.clone(), scene.clone(), obs_ms);
        }
        if self
            .tx
            .as_ref()
            .is_none_or(|tx| tx.try_send(Item::Cue(title, scene, obs_ms)).is_err())
        {
            self.state.cue_error.store(true, Relaxed);
        }
    }

    pub fn close(self, clean: bool) {
        if let Some(b) = self.backup {
            b.close(clean);
        }
        self.state.clean.store(clean, Relaxed);
        // Dropping the sole sender closes the queue, even at capacity.
    }
}

fn write(
    mut take: Take,
    format: Format,
    state: &State,
    rx: mpsc::Receiver<Item>,
    fixture: Option<&str>,
) -> Result<u64, &'static str> {
    let rate = u64::from(format.rate);
    let mut next_probe = 0;
    let mut stalled = false;
    let mut published = Alerts::default();
    let mut meter = Meter::new(format);
    let disk_error = |e: io::Error| {
        if matches!(
            e.kind(),
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
        ) {
            // A write can exhaust a volume between free-space probes.
            state.low.store(0, Relaxed);
        }
        DISK
    };
    for item in rx {
        match item {
            Item::Samples(samples) => {
                if take.wav.total >= rate && !stalled && fixture == Some("slow") {
                    stalled = true;
                    thread::sleep(std::time::Duration::from_millis(6300));
                }
                if take.wav.total >= 2 * rate && fixture == Some("failed") {
                    return Err(DISK);
                }
                take.wav.write(&samples).map_err(disk_error)?;
                let frames = take.wav.total;
                state.written.store(frames, Relaxed);
                if meter.observe(&samples)
                    && let Ok(mut snapshot) = state.measurements.try_lock()
                {
                    *snapshot = meter.readings;
                }
                if take.wav.alerts() != published
                    && let Ok(mut alerts) = state.alerts.try_lock()
                {
                    published = take.wav.alerts();
                    *alerts = published;
                }
                if frames >= next_probe {
                    let seconds = if fixture == Some("low") && frames >= 2 * rate {
                        Some(600)
                    } else {
                        drive::low(&take.wav.dir, format)
                    };
                    state.low.store(seconds.unwrap_or(UNKNOWN), Relaxed);
                    next_probe = frames + rate;
                }
            }
            Item::Cue(title, scene, obs_ms) => {
                // A failed WAV checkpoint can leave the file cursor in the
                // header. Only a separate cue-log error is safe to ignore.
                take.cue(&title, &scene, obs_ms).map_err(disk_error)?;
            }
        }
    }
    let overflow = state.overflow.load(Relaxed);
    let clean = state.clean.load(Relaxed) && !overflow;
    take.finish(!clean || take.wav.total == 0)
        .map_err(disk_error)?;
    state.cue_error.fetch_or(take.log_error, Relaxed);
    *state.alerts.lock().unwrap() = take.wav.alerts();
    *state.measurements.lock().unwrap() = meter.finish();
    if overflow {
        Err(FULL)
    } else {
        Ok(take.wav.total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs};

    #[test]
    fn one_overflow_never_stops_the_other_drive_or_resumes_a_broken_copy() {
        let format = Format {
            rate: 8000,
            channels: 2,
        };
        for primary_stalls in [true, false] {
            let (a, main) = mpsc::sync_channel(if primary_stalls { 1 } else { 4 });
            let (b, other) = mpsc::sync_channel(if primary_stalls { 4 } else { 1 });
            let sink = |tx| WavQueue {
                tx: Some(tx),
                backup: None,
                format,
                total: 0,
                state: Arc::new(State {
                    low: AtomicU64::new(UNKNOWN),
                    ..Default::default()
                }),
            };
            let mut queue = sink(a);
            let copy = sink(b);
            copy.state.low.store(10, Relaxed);
            queue.backup = Some(Box::new(copy));
            for i in 1..=3 {
                let pressure = queue.push(vec![i as f32, -0.5]).unwrap();
                assert!(!pressure.overflow && pressure.low_seconds.is_none());
            }
            let (failed, working) = if primary_stalls {
                (main, other)
            } else {
                (other, main)
            };
            assert!(matches!(failed.recv().unwrap(), Item::Samples(_)));
            assert!(matches!(
                failed.try_recv(),
                Err(mpsc::TryRecvError::Disconnected)
            ));
            queue.push(vec![4., -0.5]).unwrap();
            queue.close(true);
            let mut frames = 0;
            for block in working {
                frames += 1;
                let Item::Samples(s) = block else { panic!() };
                assert_eq!(s, [frames as f32, -0.5]);
            }
            assert_eq!(frames, 4);
        }
    }

    #[test]
    fn measurements_follow_the_surviving_writer_through_stop() {
        let format = Format {
            rate: 8000,
            channels: 2,
        };
        let take = || Take::create(&env::temp_dir(), format, true).unwrap();
        let (mut queue, progress) = WavQueue::start(take(), format, false, Some(take())).unwrap();
        let main = progress.directory.clone();
        let backup = progress.backup().unwrap().directory;
        assert_eq!(progress.measurements(), Measurements::default());
        // Reject an incomplete frame on the main queue only. The next full
        // second of inverted stereo must still reach the backup and desk.
        assert_eq!(queue.offer(vec![0.]), Err(FULL));
        queue.push([0.25, -0.25, -0.25, 0.25].repeat(4000)).unwrap();
        queue.close(true);
        let start = std::time::Instant::now();
        while !progress.finished() {
            assert!(start.elapsed().as_secs() < 10);
            thread::sleep(std::time::Duration::from_millis(2));
        }
        let m = progress.measurements();
        let frames = progress.frames();
        let saved = progress.wait().0;
        fs::remove_dir_all(main).unwrap();
        fs::remove_dir_all(backup).unwrap();
        assert_eq!(saved, Err(FULL));
        assert_eq!(frames, 8000);
        assert_eq!(m.correlation, Some(-1.));
        assert!(m.had_mono_warning);
        assert!(m.integrated_lufs.is_some() && m.true_peak_dbtp.is_some());
    }

    #[test]
    fn both_writers_keep_the_same_samples_and_cue_positions() {
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let take = || Take::create(&env::temp_dir(), format, true).unwrap();
        let (mut queue, progress) = WavQueue::start(take(), format, false, Some(take())).unwrap();
        let main = progress.directory.clone();
        let other = progress.backup().unwrap().directory;
        assert!(!progress.finished());
        queue.push([0.25, -0.5].repeat(48000)).unwrap();
        queue.cue("Doors".into(), "Wide".into(), Some(123));
        queue.push([0.125, -0.75].repeat(48000)).unwrap();
        queue.close(true);
        assert_eq!(progress.wait().0, Ok(96000));
        for name in ["Audio-001.wav", "Cues.jsonl"] {
            assert!(fs::read(main.join(name)).unwrap() == fs::read(other.join(name)).unwrap());
        }
        fs::remove_dir_all(main).unwrap();
        fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn full_queue_keeps_the_prefix_and_never_closes_up_a_gap() {
        // Drain only after filling the real queue. No sleeps, device or full disk.
        let format = Format {
            rate: 8000,
            channels: 1,
        };
        let take = Take::create(&env::temp_dir(), format, true).unwrap();
        let dir = take.wav.dir.clone();
        let (tx, rx) = mpsc::sync_channel(40);
        let state = Arc::new(State {
            low: AtomicU64::new(UNKNOWN),
            ..Default::default()
        });
        let mut queue = WavQueue {
            state: state.clone(),
            backup: None,
            tx: Some(tx),
            format,
            total: 0,
        };
        for i in 1..=30 {
            let drive = queue.push(vec![i as f32 / 32.; 8000]).unwrap();
            assert_eq!(drive.pending_ms, i * 1000);
            assert_eq!(drive.slow(), i >= 5);
            assert_eq!(queue.dry_stop_after(0), Some("master_backlog"));
            assert_eq!(
                queue.dry_stop_after(16000),
                (i >= 3).then_some("master_backlog")
            );
            assert_eq!(queue.dry_stop_after(u64::MAX), queue.dry_stop_after(16000));
            if i == 1 {
                state.low.store(10, Relaxed);
                assert_eq!(queue.dry_stop_after(16000), Some("master_low_space"));
                state.low.store(UNKNOWN, Relaxed);
            }
            if i == 8 {
                queue.cue("Bridge".into(), "Wide".into(), None);
            }
        }
        assert_eq!(queue.push(vec![0.5]), Err(FULL));
        assert_eq!(queue.push(vec![0.75]), Err(FULL));
        assert!(state.drive(8000).overflow);
        queue.close(true);
        assert_eq!(write(take, format, &state, rx, None), Err(FULL));
        let wav = fs::read(dir.join("Audio-001.wav")).unwrap();
        let log = fs::read_to_string(dir.join("Cues.jsonl")).unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(wav.len(), 60 + 30 * 8000 * 3);
        assert_eq!(
            u32::from_le_bytes(wav[56..60].try_into().unwrap()),
            30 * 8000 * 3
        );
        for (n, part) in wav[60..].chunks_exact(8000 * 3).enumerate() {
            assert!(
                part.chunks_exact(3)
                    .all(|sample| sample == [0, 0, 4 * (n as u8 + 1)])
            );
        }
        let lines: Vec<serde_json::Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[1]["audio_ms"], 8000);
        assert_eq!(lines[2]["event"], "interrupted");
    }

    #[test]
    fn stop_drains_every_queued_frame_and_keeps_the_cue_position() {
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let take = Take::create(&env::temp_dir(), format, true).unwrap();
        let dir = take.wav.dir.clone();
        let (mut queue, progress) = WavQueue::start(take, format, false, None).unwrap();
        for second in 0..12 {
            queue.push([0.25, -0.5].repeat(48000)).unwrap();
            if second == 4 {
                queue.cue("Guitar".into(), "Stage".into(), None);
            }
        }
        queue.close(true);
        let (count, _, cue_error) = progress.wait();
        assert_eq!(count, Ok(12 * 48000));
        assert!(!cue_error);
        let wav = fs::read(dir.join("Audio-001.wav")).unwrap();
        let log = fs::read_to_string(dir.join("Cues.jsonl")).unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(log.contains("\"audio_ms\":5000"));
        assert!(
            wav[60..]
                .chunks_exact(6)
                .all(|s| s == [0, 0, 32, 0, 0, 192])
        );
    }
}

#[cfg(test)]
mod disk_tests;
