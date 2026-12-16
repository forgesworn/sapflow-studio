//! A local soundcheck and recorder, independent of the UI and OBS session.
mod alerts;
mod backup;
pub use backup::BackupFolder;
mod buffer;
mod drive;
pub use alerts::{Alerts, Quiet, Report, Warning};
use buffer::DISK;
pub use buffer::{BackupStatus, WavProgress, WavQueue};
pub use drive::{Drive, FolderCheck, check_folder, check_movie_space};
mod input;
mod soundcheck;
pub use soundcheck::{Signal, Soundcheck};
mod take;
pub use input::{Input, devices};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
pub use take::{Format, WavWriter, pcm24, recover};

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

#[derive(Default, Clone)]
pub struct Status {
    pub format: Option<Format>,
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
}

enum Command {
    Record(PathBuf, Option<BackupFolder>),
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
        let shared = Arc::new(Mutex::new(Status::default()));
        let (commands, rx) = mpsc::sync_channel(32);
        let status = shared.clone();
        let input = source.clone();
        let worker = std::thread::spawn(move || {
            let result = run(input, rx, &status);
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

    pub fn status(&self) -> Status {
        let mut status = self.shared.lock().unwrap();
        if self.worker.is_finished() && !status.done {
            status.error = Some("The recording worker stopped unexpectedly.");
            status.done = true;
        }
        status.clone()
    }

    pub fn record(&mut self, parent: PathBuf) -> Result<(), &'static str> {
        self.record_with_backup(parent, None)
    }

    pub fn record_with_backup(
        &mut self,
        parent: PathBuf,
        backup: Option<BackupFolder>,
    ) -> Result<(), &'static str> {
        if self.armed || self.stopping || self.status().format.is_none() {
            return Err("Wait for the input to be ready.");
        }
        if let Some(folder) = &backup {
            folder.check(&parent)?;
        }
        self.commands
            .try_send(Command::Record(parent, backup))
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

fn run(
    source: Source,
    rx: mpsc::Receiver<Command>,
    shared: &Mutex<Status>,
) -> Result<(), &'static str> {
    let tone = source == Source::Tone;
    let mut input = input::Input::open(source)?;
    let format = input.format;
    let mut take: Option<(WavQueue, WavProgress)> = None;
    let mut last = Instant::now();
    let mut samples = Vec::new();
    let mut peaks = [0f32; 2];
    let result = loop {
        let cmd = rx.recv_timeout(Duration::from_millis(12));
        if let Err(error) = input.read(&mut samples) {
            break Err(error);
        }
        if samples.is_empty() {
            if last.elapsed() > Duration::from_secs(4) {
                break Err("No audio frames. Check microphone access and the selected input.");
            }
        } else {
            last = Instant::now();
            for p in &mut peaks {
                *p *= 0.94;
            }
            for (i, v) in samples.iter().enumerate() {
                let channel = i % usize::from(format.channels);
                peaks[channel] = peaks[channel].max(v.abs());
            }
            if let Some((queue, progress)) = &mut take
                && let Err(e) = queue.push(samples.clone())
            {
                shared.lock().unwrap().drive = progress.drive();
                break Err(e);
            }
            let mut s = shared.lock().unwrap();
            s.format = Some(format);
            s.peaks = peaks;
            s.last_frame = Some(last);
            if peaks.iter().any(|&p| p >= 1.) {
                s.last_clip = Some(last);
            }
            if let Some((_, progress)) = &take {
                s.frames = progress.frames();
                s.part =
                    s.frames.saturating_sub(1) / (u64::from(format.rate) * take::PART_SECONDS) + 1;
                s.alerts = progress.alerts();
                s.drive = progress.drive();
                s.primary_failed = progress.failed();
                s.backup = progress.backup();
            }
        }
        match cmd {
            Ok(Command::Record(parent, folder)) => {
                let new = take::Take::create(&parent, format, tone).map_err(
                    |_| "Cannot create the take. Choose a writable folder with free space.",
                )?;
                let copy = if let Some(folder) = folder {
                    let dir = folder.create(&new.wav.dir)?;
                    Some(take::Take::with_log(&dir, format, tone).map_err(|_| backup::UNWRITABLE)?)
                } else {
                    None
                };
                let directory = new.wav.dir.clone();
                take = Some(WavQueue::start(new, format, tone, copy).map_err(|_| DISK)?);
                shared.lock().unwrap().directory = Some(directory);
            }
            Ok(Command::Cue(title, scene, obs_ms)) => {
                if let Some((queue, _)) = &take {
                    queue.cue(title, scene, obs_ms);
                }
            }
            Ok(Command::Stop) => break Ok(()),
            Err(mpsc::RecvTimeoutError::Disconnected) => break Err("Capture closed."),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    drop(input);
    if let Some((queue, progress)) = take {
        queue.close(result.is_ok());
        while !progress.finished() {
            {
                let mut s = shared.lock().unwrap();
                s.frames = progress.frames();
                s.backup = progress.backup();
                s.primary_failed = progress.failed();
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let backup = progress.backup();
        let alerts = progress.alerts();
        let (saved, _, cue_error) = progress.wait();
        let mut s = shared.lock().unwrap();
        s.backup = backup;
        s.primary_failed = saved.is_err();
        s.alerts = alerts;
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
