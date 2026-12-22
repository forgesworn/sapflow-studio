//! Native camera and local movie capture. Media and permission prompts are
//! controlled by the selected platform adapter, independently of OBS.
mod card;
pub(crate) mod clock;
pub mod convert;
pub(crate) mod hw;
pub mod profile;
pub mod timecode;
pub use card::{CARD_SIZE, SceneCard};
pub mod chapters;
pub use profile::{
    ArchiveCodec, ColourSpace, DEFAULT_VIDEO_PART_MAX_BYTES, PixelFormat, RecordConfig,
    VideoProfile,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraSwitch {
    Idle,
    Switching {
        target: Option<String>,
    },
    Switched {
        camera: Option<String>,
    },
    RolledBack {
        target: Option<String>,
        reason: &'static str,
    },
    Stayed {
        target: Option<String>,
        reason: &'static str,
    },
    RollbackFailed {
        target: Option<String>,
        reason: &'static str,
    },
}

impl CameraSwitch {
    pub fn is_switching(&self) -> bool {
        matches!(self, Self::Switching { .. })
    }
}
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
pub mod lower_third;
pub(crate) mod recover_portable;
mod relay;
pub mod remote;
pub mod sync_cal;
pub use relay::{Endpoint, LocalServer, RemoteServer, Stream, StreamStatus};
pub use studio_stream::{
    AacBitrate, LADDER, ListenState, Listener, QualityRung, Secondary, StreamCodec, StreamPreset,
    Viewer,
};
#[cfg(target_os = "macos")]
mod master;
#[cfg(not(target_os = "macos"))]
mod portable;
#[cfg(not(target_os = "macos"))]
pub use portable::*;

impl Session {
    pub fn mix_status(&self) -> studio_audio::programme::Status {
        self.mix.status()
    }

    /// Change the programme only in preview. The recording, backup and
    /// broadcast share the same selection for the entire take.
    pub fn set_mix(&mut self, mix: studio_audio::programme::Mix) -> Result<(), &'static str> {
        if self.folder().is_some() || self.stopping() || self.status().finished() {
            return Err("Select the programme mix before recording.");
        }
        self.mix.select(mix)
    }

    #[cfg(all(target_os = "macos", feature = "audit-encoder"))]
    pub fn audit_monitor(&self) -> Result<studio_audio::headphones::MonitorAudit, &'static str> {
        if !self.pattern {
            return Err("Use the generated pattern for this check.");
        }
        self.mix.audit_monitor()
    }

    pub fn can_monitor(&self) -> bool {
        !self.pattern && !self.stopping() && !self.status().finished() && self.mix_status().fresh()
    }

    pub fn monitor(
        &self,
        endpoint: studio_audio::headphones::Endpoint,
    ) -> Result<studio_audio::headphones::Monitor, &'static str> {
        if !self.can_monitor() {
            return Err("Check a live mixer before starting headphones.");
        }
        self.mix.monitor(endpoint)
    }

    pub fn restore_wait(&self) -> std::time::Duration {
        self.publisher_progress()
            .map_or(std::time::Duration::ZERO, |p| p.restore_wait())
    }

    pub fn restore_video(&self) {
        if let Some(p) = self.publisher_progress() {
            p.restore_video();
        }
    }

    pub fn stream_delivery(&self) -> studio_stream::Delivery {
        self.publisher_progress()
            .map(|p| p.delivery())
            .unwrap_or_default()
    }

    pub fn stream_recoveries(&self) -> u32 {
        self.publisher_progress().map_or(0, |p| p.recoveries())
    }
}

use chrono::Local;
use serde_json::json;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

fn create_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options.mode(0o600);
    options.write(true).create_new(true).open(path)
}

pub const PREVIEW_SIZE: [usize; 2] = [640, 360];
pub const PREVIEW_BYTES: usize = PREVIEW_SIZE[0] * PREVIEW_SIZE[1] * 4;

pub enum Input<'a> {
    Pattern {
        tone: bool,
    },
    Camera {
        camera: &'a Device,
        microphone: Option<&'a Device>,
    },
}

struct Take {
    dir: PathBuf,
    backup: Option<PathBuf>,
    logs: Vec<CueLog>,
    cue_stop: OnceLock<Instant>,
    cue_timeout: AtomicBool,
}

struct CueLog {
    cues: Mutex<Option<mpsc::SyncSender<String>>>,
    pending: Arc<AtomicUsize>,
    fault: Arc<AtomicBool>,
    writer: Option<thread::JoinHandle<io::Result<()>>>,
}

// A drive stuck in sync_data can outlive the take. Bound even abandoned
// workers, without refusing a fresh WAV on a healthy volume if all cue
// workers are still busy. The disconnected log uses the same UI warning.
static CUE_WRITERS: AtomicUsize = AtomicUsize::new(0);
struct CuePermit(&'static AtomicUsize);

impl CuePermit {
    fn reserve(writers: &'static AtomicUsize) -> Option<Self> {
        writers
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < 8).then_some(n + 1)
            })
            .ok()
            .map(|_| Self(writers))
    }
}

impl Drop for CuePermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Take {
    fn with_log(dir: PathBuf, log: CueLog) -> Self {
        Self {
            dir,
            backup: None,
            logs: vec![log],
            cue_stop: OnceLock::new(),
            cue_timeout: AtomicBool::new(false),
        }
    }

    fn new(parent: &Path, pattern: bool) -> io::Result<Self> {
        let kind = if pattern { "Video test" } else { "Camera" };
        let stem = format!("{} {}", kind, Local::now().format("%Y-%m-%d %H-%M-%S"));
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            let mut private = builder;
            private.mode(0o700);
            private
        };
        for n in 1..=99 {
            let dir = parent.join(if n == 1 {
                stem.clone()
            } else {
                format!("{stem} ({n})")
            });
            match builder.create(&dir) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
            let log = CueLog::new(&dir)?;
            return Ok(Self::with_log(dir, log));
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn prepare(
        parent: &Path,
        pattern: bool,
        audio: bool,
        backup: Option<&studio_audio::BackupFolder>,
    ) -> Result<Self, &'static str> {
        if let Some(b) = backup {
            if !audio {
                return Err("Choose an audio input to back up a WAV.");
            }
            b.check(parent)?;
        }
        let mut take =
            Self::new(parent, pattern).map_err(|_| "Choose a writable folder with free space.")?;
        if let Some(b) = backup {
            let dir = b.create(&take.dir)?;
            take.logs
                .push(CueLog::new(&dir).map_err(|_| "Cannot write the backup cue log.")?);
            take.backup = Some(dir);
        }
        Ok(take)
    }

    // Closing the sole senders drains accepted marks and lets each
    // writer release its file and permit even if the desk keeps the take.
    fn close_cues(&self) {
        for log in &self.logs {
            log.cues.lock().unwrap().take();
        }
    }

    fn saving_cues(&self) -> bool {
        self.saving_cues_at(Instant::now())
    }

    // Called only once capture has stopped. Both drives share the same
    // deadline. A blocked sync may still finish on its own worker later.
    // Never join it on the UI thread or forget the warning after timeout.
    fn saving_cues_at(&self, now: Instant) -> bool {
        if self.cue_timeout.load(Ordering::Acquire) || !self.logs.iter().any(CueLog::saving_cues) {
            return false;
        }
        if now.duration_since(*self.cue_stop.get_or_init(|| now)) >= Duration::from_secs(2) {
            self.cue_timeout.store(true, Ordering::Release);
            return false;
        }
        true
    }

    fn cue_error(&self) -> bool {
        self.cue_timeout.load(Ordering::Acquire) || self.logs.iter().any(CueLog::failed)
    }
}

impl CueLog {
    fn new(dir: &Path) -> io::Result<Self> {
        Self::open(dir, &CUE_WRITERS)
    }

    fn open(dir: &Path, writers: &'static AtomicUsize) -> io::Result<Self> {
        let Some(permit) = CuePermit::reserve(writers) else {
            return Ok(Self {
                cues: Mutex::default(),
                pending: Arc::default(),
                fault: Arc::new(AtomicBool::new(true)),
                writer: None,
            });
        };
        // A drive pause during a cue must leave Stop and the meters responsive.
        let mut out = create_file(&dir.join("Cues.jsonl"))?;
        Self::start(permit, move |line| {
            out.write_all(line.as_bytes())?;
            out.sync_data()
        })
    }

    fn start(
        permit: CuePermit,
        save: impl FnMut(&str) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let (cues, rx) = mpsc::sync_channel::<String>(64);
        let pending = Arc::new(AtomicUsize::new(0));
        let fault = Arc::new(AtomicBool::new(false));
        let error = fault.clone();
        let backlog = pending.clone();
        let writer = thread::Builder::new()
            .name("Studio cues".into())
            .spawn(move || {
                let _permit = permit;
                let mut save = save; // Close the file before returning the permit.
                for line in rx {
                    save(&line).inspect_err(|_| error.store(true, Ordering::Release))?;
                    backlog.fetch_sub(1, Ordering::Release);
                }
                Ok(())
            })?;
        Ok(Self {
            cues: Mutex::new(Some(cues)),
            pending,
            fault,
            writer: Some(writer),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasterStatus {
    Writing,
    Saved(u64),
    CheckTiming(u64),
    Failed(&'static str),
}

const SLOW_MOVIE: &str = "Local video stopped to let the WAV catch up.";
const LOW_MOVIE: &str = "Local video stopped to save space for the WAV.";
const FAILED_MOVIE: &str = "Local video incomplete. Check the take folder and drive.";

impl Status {
    pub fn short_rehearsal(self, stream: Option<StreamStatus>) -> bool {
        self.movie_error() == Some(LOW_MOVIE) && matches!(stream, Some(StreamStatus::Saved(_)))
    }
}

impl CueLog {
    fn failed(&self) -> bool {
        self.fault.load(Ordering::Acquire)
            || self.writer.as_ref().is_some_and(|writer| {
                writer.is_finished() && self.pending.load(Ordering::Acquire) != 0
            })
    }

    fn saving_cues(&self) -> bool {
        // Overflow loses one cue, but the earlier accepted ones still
        // need their syncs. A terminated worker cannot make progress.
        self.writer
            .as_ref()
            .is_some_and(|writer| !writer.is_finished())
            && self.pending.load(Ordering::Acquire) != 0
    }
}

impl Take {
    fn mark(
        &mut self,
        title: &str,
        milliseconds: i64,
        frames: i64,
        pending: i64,
        clock: Option<(u64, u32)>,
    ) -> Result<(), &'static str> {
        // Keep the audio position separate from asynchronous picture
        // completion. A submitted picture is never evidence of a disk write.
        let mut cue = json!({"title":title.trim(),"movie_ms":milliseconds,"frames_written":frames,"video_pending":pending});
        if let Some((at, rate)) = clock {
            cue["master_frame"] = json!(at);
            cue["sample_rate"] = json!(rate);
        }
        let mut line = cue.to_string();
        line.push('\n');
        let mut result = Ok(());
        for log in &mut self.logs {
            log.pending.fetch_add(1, Ordering::Relaxed);
            let cues = log.cues.get_mut().unwrap();
            if cues
                .as_ref()
                .is_none_or(|tx| tx.try_send(line.clone()).is_err())
            {
                log.fault.store(true, Ordering::Release);
                log.pending.fetch_sub(1, Ordering::Relaxed);
                result = Err("Could not queue this cue on every drive. Check the cue logs.");
            }
        }
        result
    }
}

impl Session {
    fn saving_outputs(&self, take: Option<&Take>, master_pending: impl FnOnce() -> bool) -> bool {
        // Capture can also end on its own, without an explicit Stop.
        if let Some(take) = take {
            take.close_cues();
        }
        // Poll cues last. A slower WAV, stem or stream drain must never
        // consume the two seconds allowed for the final cue sync.
        self.stream_status().is_some_and(|s| !s.finished())
            || self.secondary_status().is_some_and(|s| !s.finished())
            || self
                .publisher_progress()
                .is_some_and(studio_stream::Progress::report_pending)
            || self.mix_status().saving
            || master_pending()
            || take.is_some_and(Take::saving_cues)
    }

    pub fn record(&mut self, parent: &Path) -> Result<(), &'static str> {
        self.record_take(parent, None, None)
    }

    pub fn stream_and_record(&mut self, parent: &Path, stream: Stream) -> Result<(), &'static str> {
        self.record_take(parent, Some(stream), None)
    }

    pub fn measurements(&self) -> studio_audio::Measurements {
        self.progress()
            .map(studio_audio::WavProgress::measurements)
            .unwrap_or_default()
    }
    pub fn secondary_status(&self) -> Option<StreamStatus> {
        self.publisher_progress()?.secondary()
    }
    pub fn backup(&self) -> Option<studio_audio::BackupStatus> {
        let status = self.progress()?.backup()?;
        let status = studio_audio::BackupStatus {
            check_timing: self.backup_clock_warning(),
            ..status
        };
        Some(status)
    }
}

#[cfg(test)]
mod programme_tests {
    use super::*;
    use studio_audio::{Audience, ChannelRoute, PreRoll, Tracks, programme::Mix};

    // The tests can run alongside unrelated video takes. Exercise the
    // same bounded permit pool without occupying their production slots.
    static CUE_TEST_WRITERS: AtomicUsize = AtomicUsize::new(0);

    struct Local(PathBuf);

    impl Drop for Local {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn stalled_cue_sync_cannot_wedge_stop_or_silently_clear_its_warning() {
        let path = std::env::temp_dir().join(format!("studio-cue-stop-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let local = Local(path);
        let mut take = Take::new(&local.0, true).unwrap();
        let (entered, waiting) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        take.logs.push(
            CueLog::start(
                CuePermit::reserve(&CUE_TEST_WRITERS).unwrap(),
                move |line| {
                    entered.send(line.to_owned()).unwrap();
                    gate.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(())
                },
            )
            .unwrap(),
        );
        take.mark("Encore", 1250, 36, 2, Some((60000, 48000)))
            .unwrap();
        let line = waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        let stop = Instant::now();
        assert!(take.saving_cues_at(stop));
        assert!(take.saving_cues_at(stop + Duration::from_millis(1999)));
        assert!(!take.cue_error());
        assert!(!take.saving_cues_at(stop + Duration::from_secs(2)));
        assert!(take.cue_error());
        release.send(()).unwrap();
        for log in take.logs.drain(..) {
            drop(log.cues);
            log.writer.unwrap().join().unwrap().unwrap();
            assert_eq!(log.pending.load(Ordering::Acquire), 0);
        }
        assert_eq!(
            fs::read_to_string(take.dir.join("Cues.jsonl")).unwrap(),
            line
        );
        assert!(!take.saving_cues());
        assert!(take.cue_error());
    }

    #[test]
    fn unavailable_cue_worker_reports_the_gap_without_holding_up_the_take() {
        let path = std::env::temp_dir().join(format!("studio-cue-limit-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let local = Local(path);
        static BUSY: AtomicUsize = AtomicUsize::new(0);
        let permits = (0..8)
            .map(|_| CuePermit::reserve(&BUSY).unwrap())
            .collect::<Vec<_>>();
        let log = CueLog::open(&local.0, &BUSY).unwrap();
        assert!(!local.0.join("Cues.jsonl").exists());
        let mut take = Take::with_log(local.0.clone(), log);
        assert!(take.cue_error());
        assert!(take.mark("Unwritten", 0, 1, 0, None).is_err());
        assert!(!take.saving_cues());
        drop(permits);
        assert_eq!(BUSY.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn cue_write_failure_remains_visible_after_the_writer_exits() {
        let log = CueLog::start(CuePermit::reserve(&CUE_TEST_WRITERS).unwrap(), |_| {
            Err(io::ErrorKind::StorageFull.into())
        })
        .unwrap();
        let mut take = Take::with_log(PathBuf::new(), log);
        take.mark("Encore", 1, 2, 0, None).unwrap();
        take.close_cues();
        let result = take.logs[0].writer.take().unwrap().join().unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert!(!take.saving_cues());
        assert!(take.cue_error());
    }

    #[test]
    fn full_cue_queue_keeps_the_warning_and_drains_every_accepted_mark() {
        let (entered, saved) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let mut first = true;
        let log = CueLog::start(
            CuePermit::reserve(&CUE_TEST_WRITERS).unwrap(),
            move |line| {
                entered.send(line.to_owned()).unwrap();
                if first {
                    first = false;
                    gate.recv_timeout(Duration::from_secs(5)).unwrap();
                }
                Ok(())
            },
        )
        .unwrap();
        let mut take = Take::with_log(PathBuf::new(), log);
        take.mark("Opening", 0, 1, 0, None).unwrap();
        assert!(
            saved
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .contains("Opening")
        );
        for i in 0..64 {
            take.mark("Song", i, i, 0, None).unwrap();
        }
        assert!(take.mark("Overflow", 65, 65, 0, None).is_err());
        assert!(take.cue_error());
        take.close_cues();
        assert!(take.saving_cues());
        release.send(()).unwrap();
        for i in 0..64 {
            let row = saved.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&row).unwrap()["movie_ms"],
                i
            );
        }
        assert!(matches!(
            saved.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        assert!(!take.saving_cues());
        assert!(take.cue_error());
        assert_eq!(take.logs[0].pending.load(Ordering::Acquire), 0);
    }

    #[test]
    fn cue_grace_begins_only_after_media_and_clean_close_releases_the_writer() {
        let mut session = Session::open(Input::Pattern { tone: true }).unwrap();
        let (entered, waiting) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        static ACTIVE: AtomicUsize = AtomicUsize::new(0);
        let log = CueLog::start(CuePermit::reserve(&ACTIVE).unwrap(), move |_| {
            entered.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        })
        .unwrap();
        let mut take = Take::with_log(PathBuf::new(), log);
        take.mark("Encore", 1000, 30, 0, None).unwrap();
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(session.saving_outputs(Some(&take), || true));
        assert!(take.cue_stop.get().is_none());
        assert!(take.logs[0].cues.lock().unwrap().is_none());
        assert!(session.saving_outputs(Some(&take), || false));
        assert!(take.cue_stop.get().is_some());
        assert_eq!(ACTIVE.load(Ordering::Relaxed), 1);
        release.send(()).unwrap();
        assert!(matches!(
            waiting.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        take.logs[0].writer.take().unwrap().join().unwrap().unwrap();
        assert_eq!(ACTIVE.load(Ordering::Relaxed), 0);
        assert!(!session.saving_outputs(Some(&take), || false));
        assert!(!take.cue_error());
        session.stop();
    }

    #[test]
    fn cue_synced_before_final_poll_wins_over_an_expired_deadline() {
        let path = std::env::temp_dir().join(format!("studio-cue-saved-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let local = Local(path);
        let take = Take::new(&local.0, true).unwrap();
        let pending = &take.logs[0].pending;
        pending.store(1, Ordering::Release);
        let stop = Instant::now();
        assert!(take.saving_cues_at(stop));
        pending.store(0, Ordering::Release);
        assert!(!take.saving_cues_at(stop + Duration::from_secs(3)));
        assert!(!take.cue_error());
    }

    fn samples(dir: &Path) -> Vec<i32> {
        let bytes = fs::read(dir.join("Audio-001.wav")).unwrap();
        let size = u32::from_le_bytes(bytes[56..60].try_into().unwrap()) as usize;
        bytes[60..60 + size]
            .chunks_exact(3)
            .map(|b| i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8)
            .collect()
    }

    // Optional independent decoder for this generated fixture only. It is
    // never invoked by Studio. Check both published pilots after AAC delay.
    #[cfg(target_os = "macos")]
    fn verify_aac(path: &Path, master_frames: u64, gain: f64) {
        let playback = readback(path, true).unwrap();
        assert!(playback.peak.is_some_and(|peak| peak > 4000));
        if std::env::var_os("STUDIO_TEST_DECODE_MIX").is_none() {
            return;
        }
        let decoded = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(path)
            .args(["-map", "0:a:0", "-t", "4", "-f", "f32le", "-"])
            .output()
            .unwrap();
        assert!(decoded.status.success());
        let frames = decoded.stdout.len() / 8;
        assert!(
            master_frames.abs_diff(frames as u64) <= 3072,
            "Unexpected AAC duration, {frames} decoded, {master_frames} on master"
        );
        let mut pilot = [[(0., 0.); 2]; 2];
        for (i, pair) in decoded
            .stdout
            .chunks_exact(8)
            .skip(4800)
            .take(96000)
            .enumerate()
        {
            for (side, sample) in pair.chunks_exact(4).enumerate() {
                let value = f64::from(f32::from_le_bytes(sample.try_into().unwrap()));
                for (bin, hz) in [440., 880.].into_iter().enumerate() {
                    let (sin, cos) = (std::f64::consts::TAU * hz * i as f64 / 48000.).sin_cos();
                    pilot[side][bin].0 += value * sin;
                    pilot[side][bin].1 += value * cos;
                }
            }
        }
        for side in pilot {
            let [audience, main] = side.map(|(x, y)| x.hypot(y) / 48000.);
            assert!(
                (main - 0.04 / (1. + gain)).abs() < 0.005,
                "Main pilot {main}"
            );
            let ratio = audience / main;
            assert!((ratio - gain).abs() < 0.03, "Audience/main ratio {ratio}");
            println!(
                "{} · {frames} decoded frames · audience {:.2} dB",
                path.file_name().unwrap().to_string_lossy(),
                20. * ratio.log10()
            );
        }
    }

    fn wait(session: &Session, ready: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(14);
        while !ready(session) {
            let s = session.status();
            assert!(s.error().is_none() && Instant::now() < deadline, "{s:?}");
            thread::sleep(Duration::from_millis(12));
        }
    }

    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "requires a hardware H.264 encoder on macOS"
    )]
    fn rehearsal_shares_the_selected_master_clock_and_keeps_preview_private() {
        let path = std::env::temp_dir().join(format!("studio-mix-check-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let local = Local(path);
        let mut session = Session::open(Input::Pattern { tone: true }).unwrap();
        wait(&session, |s| {
            s.status().preview > 0 && s.mix_status().mix.is_some()
        });
        let mix = Mix {
            route: ChannelRoute::Mono(2),
            tracks: Tracks {
                dry: [1, 2, 0, 0],
                dry_names: [studio_audio::StemName::EMPTY; studio_audio::STEMS],
                audience: Some(Audience {
                    channel: 1,
                    db: -12,
                }),
            },
            preroll: PreRoll::Seconds15,
        };
        session.set_mix(mix).unwrap();
        wait(&session, |s| {
            !s.mix_status().pending && s.mix_status().preroll_frames >= 4800
        });
        assert!(!session.can_monitor());
        assert_eq!(fs::read_dir(&local.0).unwrap().count(), 0);
        session
            .stream_and_record(&local.0, Stream::Rehearsal)
            .unwrap();
        assert!(session.set_mix(Mix::new(2).unwrap()).is_err());
        wait(&session, |s| s.status().milliseconds >= 2300);
        session.stop();
        wait(&session, |s| s.status().finished());
        assert_eq!(session.status().error(), None);
        assert!(
            matches!(session.stream_status(), Some(StreamStatus::Saved(n)) if n>0),
            "{:?}",
            session.stream_status()
        );
        let Some(MasterStatus::Saved(frames)) = session.master_status() else {
            panic!("Missing WAV master")
        };
        let dir = session.folder().unwrap();
        let s = session.mix_status();
        assert_eq!(s.tracks.saved, 2);
        assert!(!s.tracks.report_failed);
        assert_eq!(s.preroll_saved, Some(true));
        let private = samples(&dir.join("Pre-roll"));
        assert_eq!(private.len() as u64, 2 * s.preroll_frames);
        let master = samples(dir);
        let left = samples(&dir.join("Dry channel 01"));
        let right = samples(&dir.join("Dry channel 02"));
        assert_eq!(left.len() as u64, frames);
        assert_eq!(left.len(), right.len());
        assert_ne!(left, right);
        assert_eq!(master.len(), left.len() * 2);
        #[cfg(target_os = "macos")]
        assert_eq!(frames, session.status().frames as u64 * 1600);
        let gain = 10f64.powf(-12. / 20.);
        #[cfg(target_os = "macos")]
        for file in ["Video-001.mp4", "Stream.mp4"] {
            verify_aac(&dir.join(file), frames, gain);
        }
        for ((pair, l), r) in master.chunks_exact(2).zip(left).zip(right) {
            assert_eq!(pair[0], pair[1]);
            let expected = (f64::from(r) + gain * f64::from(l)) / (1. + gain);
            assert!((f64::from(pair[0]) - expected).abs() <= 2.);
        }
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("Channels.json")).unwrap()).unwrap();
        assert_eq!(report["private_pre_roll"]["complete"], true);
        assert_eq!(
            report["private_pre_roll"]["expected_frames"],
            s.preroll_frames
        );
        assert_eq!(report["pre_roll_frames"], 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a hardware H.264 encoder on macOS"]
    fn local_movie_faults_leave_the_wav_and_rehearsal_running_until_stopped() {
        const FAULTS: [&str; 10] = [
            "encoder-open",
            "writer-open",
            "encoder",
            "encoder-stall",
            "movie",
            "low-inflight",
            "writer-start-stall",
            "writer-audio-stall",
            "writer-video-stall",
            "writer-finish-stall",
        ];
        let Ok(fault) = std::env::var("STUDIO_MOVIE_FAULT_CHILD") else {
            // Give each generated session its own environment without changing
            // a process-wide simulation flag under other tests.
            for fault in FAULTS {
                let result = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--ignored", "--exact", "--nocapture",
                        "programme_tests::local_movie_faults_leave_the_wav_and_rehearsal_running_until_stopped"])
                    .env("STUDIO_MOVIE_FAULT_CHILD",fault)
                    .env("STUDIO_TEST_DRIVE",fault)
                    .status().unwrap();
                assert!(result.success(), "Movie fault {fault}");
            }
            return;
        };
        assert!(FAULTS.contains(&fault.as_str()));
        let path = std::env::temp_dir().join(format!("studio-movie-fault-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let local = Local(path);
        let mut session = Session::open(Input::Pattern { tone: true }).unwrap();
        wait(&session, |s| {
            s.status().preview > 0 && s.mix_status().mix.is_some()
        });
        session
            .stream_and_record(&local.0, Stream::Rehearsal)
            .unwrap();
        let stalled_finish = fault == "writer-finish-stall";
        let armed = Instant::now();
        wait(&session, |s| {
            let status = s.status();
            // A writer can have accepted frames still awaiting confirmation
            // when the encoder stops. Snapshot only after these drain.
            let ready = match fault.as_str() {
                "writer-finish-stall" => status.frames > 0,
                "movie" | "encoder" | "encoder-stall" => {
                    status.movie_error().is_some() && status.video_pending == 0
                }
                _ => status.movie_error().is_some(),
            };
            ready && status.milliseconds >= 250
        });
        let broken = session.status();
        assert!(broken.active() && broken.error().is_none());
        assert_eq!(broken.movie_error().is_none(), stalled_finish);
        assert_eq!(
            broken.frames == 0,
            fault.ends_with("-open") || fault == "writer-start-stall"
        );
        let before = session.wav_frames();
        session.mark("After the local video fault").unwrap();
        // Cross the four-second live watchdog in one blocked-append case.
        // In the other, stop just before that deadline and ensure it holds.
        let wait_until = if fault == "writer-audio-stall" {
            5500
        } else if fault == "low-inflight" {
            3500
        } else {
            2700
        };
        wait(&session, |s| {
            s.status().milliseconds >= wait_until && s.wav_frames() > before
        });
        if fault == "writer-audio-stall" {
            assert_eq!(session.status().video_pending, 0);
        }
        assert!(session.wav_frames() > before);
        if !stalled_finish {
            assert_eq!(session.status().frames, broken.frames);
        }
        if fault.ends_with("-stall") {
            // A synchronous stall would block ten seconds in the generated
            // fixture. The WAV and relay must continue at their usual rate.
            let max_elapsed = if fault == "writer-audio-stall" { 8 } else { 5 };
            assert!(
                armed.elapsed() < Duration::from_secs(max_elapsed),
                "{fault}"
            );
        }
        let stopping = Instant::now();
        session.stop();
        assert!(session.stopping());
        wait(&session, |s| s.status().finished());
        if stalled_finish {
            assert!(stopping.elapsed() >= Duration::from_secs(3));
            assert_eq!(session.status().error(), Some(FAILED_MOVIE));
        } else {
            assert_eq!(session.status().error(), broken.movie_error());
        }
        if fault.ends_with("-stall") {
            let limit = if stalled_finish { 7 } else { 2 };
            assert!(stopping.elapsed() < Duration::from_secs(limit), "{fault}");
        }
        assert!(!session.cue_error());
        assert!(matches!(session.master_status(),Some(MasterStatus::Saved(n)) if n>=129600));
        assert!(
            matches!(session.stream_status(),Some(StreamStatus::Saved(n)) if n>0),
            "{fault}, {:?}",
            session.stream_status()
        );
        let received = readback(&session.folder().unwrap().join("Stream.mp4"), true).unwrap();
        assert!(received.peak.is_some_and(|level| level > 4000));
        if fault == "low-inflight" {
            assert_eq!(broken.movie_error(), Some(LOW_MOVIE));
            assert!(session.status().short_rehearsal(session.stream_status()));
            assert!(matches!(session.master_status(),Some(MasterStatus::Saved(n)) if n>=168000));
            if std::env::var_os("STUDIO_TEST_DECODE_MIX").is_some() {
                let probe = std::process::Command::new("ffprobe")
                    .args([
                        "-v",
                        "error",
                        "-show_entries",
                        "stream=codec_type,duration",
                        "-of",
                        "json",
                    ])
                    .arg(session.folder().unwrap().join("Stream.mp4"))
                    .output()
                    .unwrap();
                assert!(probe.status.success());
                let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
                let tracks = info["streams"].as_array().unwrap();
                assert_eq!(tracks.len(), 2);
                for track in tracks {
                    let seconds = track["duration"].as_str().unwrap().parse::<f64>().unwrap();
                    assert!((2.5..2.75).contains(&seconds), "{track}");
                }
                println!("Private stream at the 2.6 second cut {info}");
            }
        }
        if fault.ends_with("-stall") || fault == "low-inflight" {
            let saved = session.status();
            let pcm = samples(session.folder().unwrap());
            assert_eq!(
                pcm.len() as i64 / 2,
                ((saved.milliseconds * 30 + 500) / 1000 + 1) * 1600
            );
            assert!(
                pcm.chunks_exact(2 * 1600)
                    .all(|batch| batch.iter().any(|v| *v != 0))
            );
            // A late file callback must never revive or change the take.
            thread::sleep(Duration::from_millis(100));
            assert_eq!(session.status().frames, saved.frames);
            assert_eq!(session.status().movie_error(), saved.movie_error());
            println!(
                "{fault} kept {} master frames, stopped in {:?}",
                pcm.len() / 2,
                stopping.elapsed()
            );
        }
    }
}
