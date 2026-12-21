//! Per-writer disk faults against small, real temporary WAVs. Both folders
//! can live on the same device. No system quotas or free space are changed.
use super::*;
use crate::{
    pcm24, recover,
    take::{DiskFault, TakeMeta, unique_dir},
};
use std::{
    fs,
    time::{Duration, Instant},
};

const FORMAT: Format = Format {
    rate: 8000,
    channels: 2,
};
const FILE: &str = "Audio-001.wav";
const RATE: usize = FORMAT.rate as usize;
const STRIDE: usize = 6;

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(
            unique_dir(
                &std::env::temp_dir(),
                format!("studio-drive-{}", std::process::id()),
            )
            .unwrap(),
        )
    }

    fn take(&self) -> Take {
        Take::with_log_meta(&self.0, FORMAT, true, TakeMeta::default()).unwrap()
    }

    fn check(&self, frames: usize) {
        let bytes = fs::read(self.0.join(FILE)).unwrap();
        assert_eq!(bytes.len(), 60 + frames * STRIDE);
        assert_eq!(size(&bytes), frames * STRIDE);
        assert!(bytes[60..] == expected(frames));
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn size(bytes: &[u8]) -> usize {
    u32::from_le_bytes(bytes[56..60].try_into().unwrap()) as usize
}

fn wait(until: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !until() {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(2));
    }
}

fn block(second: usize) -> Vec<f32> {
    let x = (second + 1) as f32 / 64.;
    [x, -x].repeat(RATE)
}

fn expected(frames: usize) -> Vec<u8> {
    let mut pcm = Vec::new();
    let signal: Vec<_> = (0..frames.div_ceil(RATE)).flat_map(block).collect();
    pcm24(&signal[..2 * frames], &mut pcm);
    pcm
}

#[test]
fn mid_frame_disk_full_keeps_the_other_wav_live_and_the_entire_recoverable_prefix() {
    for failed_primary in [true, false] {
        let primary = Folder::new();
        let backup = Folder::new();
        let mut a = primary.take();
        let mut b = backup.take();
        let failed = if failed_primary { &mut a } else { &mut b };
        // Include both four-byte size fields from the first checkpoint.
        let whole = RATE + 1009;
        failed
            .wav
            .inject(DiskFault::FullAfter(whole * STRIDE + 8 + 5));
        let (mut q, progress) = WavQueue::start(a, FORMAT, false, Some(b)).unwrap();
        q.push(block(0)).unwrap();
        q.push(block(1)).unwrap();
        wait(|| {
            if failed_primary {
                progress.failed()
            } else {
                progress.backup().unwrap().failed()
            }
        });
        for n in 2..5 {
            let drive = q.push(block(n)).unwrap();
            assert_eq!(drive.failed, failed_primary);
            if failed_primary {
                assert_eq!(drive.low_seconds, Some(0));
                assert!(drive.protect_master());
            }
        }
        q.close(true);
        wait(|| progress.finished());
        let copy = progress.backup().unwrap();
        assert_eq!(progress.frames(), (5 * RATE) as u64);
        assert_eq!(copy.saved(), failed_primary);
        let main = progress.wait().0;
        let (failed, survivor, result) = if failed_primary {
            (&primary, &backup, main)
        } else {
            assert_eq!(main, Ok((5 * RATE) as u64));
            (&backup, &primary, copy.result.unwrap())
        };
        assert_eq!(result, Err(DISK));
        survivor.check(5 * RATE);
        let original = failed.0.join(FILE);
        let recovery = survivor.0.join("Recovered.wav");
        let before = fs::read(&original).unwrap();
        assert_eq!(size(&before), RATE * STRIDE);
        assert_eq!(before.len(), 60 + whole * STRIDE + 5);
        assert_eq!(
            recover(&original, &recovery).unwrap(),
            (whole * 1000 / RATE) as u64
        );
        let saved = fs::read(&recovery).unwrap();
        assert_eq!(size(&saved), whole * STRIDE);
        assert!(saved[60..] == expected(whole));
        assert!(recover(&original, &recovery).is_err());
        assert!(recover(&original, &original).is_err());
        assert!(fs::read(original).unwrap() == before);
        assert!(fs::read(recovery).unwrap() == saved);
    }
}

#[test]
fn stalled_primary_drains_only_its_first_thirty_seconds_while_the_backup_continues() {
    let primary = Folder::new();
    let backup = Folder::new();
    let mut a = primary.take();
    let (release, gate) = mpsc::channel();
    a.wav.inject(DiskFault::Stall(gate));
    let (mut q, progress) = WavQueue::start(a, FORMAT, false, Some(backup.take())).unwrap();
    for n in 0..32 {
        let drive = q.push(block(n)).unwrap();
        if n < 30 {
            assert_eq!(drive.pending_ms, ((n + 1) * 1000) as u64);
            assert_eq!(drive.slow(), n >= 4);
        } else {
            assert!(drive.failed && drive.protect_master());
        }
        if n == 15 {
            wait(|| progress.backup().unwrap().frames == (16 * RATE) as u64);
        }
    }
    assert!(progress.drive().overflow);
    q.cue("Encore".into(), "Stage".into(), None);
    q.close(true);
    wait(|| progress.backup().unwrap().saved());
    assert!(!progress.finished());
    backup.check(32 * RATE);
    release.send(()).unwrap();
    assert_eq!(progress.wait().0, Err(FULL));
    primary.check(30 * RATE);
    for (folder, outcome) in [(&primary, "interrupted"), (&backup, "stop")] {
        let log = fs::read_to_string(folder.0.join("Cues.jsonl")).unwrap();
        assert!(log.contains(outcome));
        assert_eq!(log.contains("Encore"), outcome == "stop");
    }
}

#[test]
fn exit_before_finalisation_recovers_even_the_frames_after_the_last_checkpoint() {
    const CHILD: &str = "STUDIO_TEST_UNFINALISED_WAV";
    if let Some(dir) = std::env::var_os(CHILD) {
        let path = PathBuf::from(dir);
        assert!(path.starts_with(std::env::temp_dir()));
        let mut wav = crate::WavWriter::new(&path, FORMAT).unwrap();
        wav.write(&block(0)).unwrap();
        wav.write(&block(1)[..2468]).unwrap();
        // Skip finish and every Rust destructor, only inside this test process.
        std::process::exit(73);
    }
    let dir = Folder::new();
    let test = std::thread::current();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test.name().unwrap()])
        .env(CHILD, &dir.0)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let original = dir.0.join(FILE);
    let copy = dir.0.join("Copy.wav");
    let before = fs::read(&original).unwrap();
    assert_eq!(size(&before), RATE * STRIDE);
    recover(&original, &copy).unwrap();
    let recovered = fs::read(copy).unwrap();
    assert_eq!(size(&recovered), (RATE + 1234) * STRIDE);
    assert!(recovered[60..] == expected(RATE + 1234));
    assert!(fs::read(original).unwrap() == before);
}
