//! Native camera and local movie capture. Media and permission prompts are
//! controlled by the selected platform adapter, independently of OBS.
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(target_os = "macos")]
pub mod lower_third;
mod relay;
#[cfg(target_os = "macos")]
pub mod remote;
pub use relay::{Endpoint, LocalServer, RemoteServer, Stream, StreamStatus};
pub use studio_stream::{ListenState, Listener, Secondary, Viewer};
#[cfg(target_os = "macos")]
mod master;
#[cfg(not(target_os = "macos"))]
mod portable;
#[cfg(not(target_os = "macos"))]
pub use portable::*;

impl Session {
    pub fn restore_wait(&self) -> std::time::Duration {
        self.publisher_progress()
            .map_or(std::time::Duration::ZERO, |p| p.restore_wait())
    }

    pub fn restore_video(&self) {
        if let Some(p) = self.publisher_progress() {
            p.restore_video();
        }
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
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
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
}

struct CueLog {
    cues: mpsc::SyncSender<String>,
    pending: Arc<AtomicUsize>,
    writer: thread::JoinHandle<io::Result<()>>,
}

impl Take {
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
            return Ok(Self {
                dir,
                backup: None,
                logs: vec![log],
            });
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

    fn saving_cues(&self) -> bool {
        self.logs.iter().any(CueLog::saving_cues)
    }

    fn cue_error(&self) -> bool {
        self.logs.iter().any(|log| log.writer.is_finished())
    }
}

impl CueLog {
    fn new(dir: &Path) -> io::Result<Self> {
        // A drive pause during a cue must leave Stop and the meters responsive.
        let mut out = create_file(&dir.join("Cues.jsonl"))?;
        let (cues, rx) = mpsc::sync_channel::<String>(64);
        let pending = Arc::new(AtomicUsize::new(0));
        let backlog = pending.clone();
        let writer = thread::Builder::new()
            .name("Studio cues".into())
            .spawn(move || {
                for line in rx {
                    out.write_all(line.as_bytes())?;
                    out.sync_data()?;
                    backlog.fetch_sub(1, Ordering::Release);
                }
                Ok(())
            })?;
        Ok(Self {
            cues,
            pending,
            writer,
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
    fn saving_cues(&self) -> bool {
        self.pending.load(Ordering::Acquire) != 0 && !self.writer.is_finished()
    }
}

impl Take {
    fn mark(&mut self, title: &str, milliseconds: i64, frames: i64) -> Result<(), &'static str> {
        let mut line =
            json!({"title":title.trim(),"movie_ms":milliseconds,"frames_written":frames})
                .to_string();
        line.push('\n');
        let mut result = Ok(());
        for log in &self.logs {
            log.pending.fetch_add(1, Ordering::Relaxed);
            if log.cues.try_send(line.clone()).is_err() {
                log.pending.fetch_sub(1, Ordering::Relaxed);
                result = Err("Could not queue this cue on every drive. Check the cue logs.");
            }
        }
        result
    }
}

impl Session {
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
        self.progress()?.backup()
    }
}
