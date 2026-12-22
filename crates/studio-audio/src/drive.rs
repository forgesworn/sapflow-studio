//! Check the selected volume off the capture thread. This is a budget, never
//! an allocation. Another application or a burst of video can consume it.
use crate::Format;
use std::path::Path;

const MARGIN: u64 = 64 << 20;
const RESERVE_SECONDS: u64 = 15 * 60;
const QUALIFY_DEFAULT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SpeedClass {
    BelowV30,
    V30,
    V60,
    V90,
}

impl SpeedClass {
    pub fn from_mb_per_sec(mb_per_sec: f64) -> Self {
        if mb_per_sec >= 90.0 {
            Self::V90
        } else if mb_per_sec >= 60.0 {
            Self::V60
        } else if mb_per_sec >= 30.0 {
            Self::V30
        } else {
            Self::BelowV30
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::BelowV30 => "< V30",
            Self::V30 => "V30 (30 MB/s)",
            Self::V60 => "V60 (60 MB/s)",
            Self::V90 => "V90 (90 MB/s)",
        }
    }

    pub const fn min_mb_per_sec(self) -> f64 {
        match self {
            Self::BelowV30 => 0.0,
            Self::V30 => 30.0,
            Self::V60 => 60.0,
            Self::V90 => 90.0,
        }
    }

    pub fn required_for_bytes_per_sec(bytes_per_sec: u64) -> Self {
        let target_mb = (bytes_per_sec as f64 * 1.5) / 1_000_000.0;
        if target_mb > 60.0 {
            Self::V90
        } else if target_mb > 30.0 {
            Self::V60
        } else {
            Self::V30
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub struct DriveQualification {
    pub bytes_written: u64,
    pub elapsed_ms: u64,
    pub sustained_mb_per_sec: f64,
    pub speed_class: SpeedClass,
    pub meets_target: bool,
    pub required_mb_per_sec: f64,
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct Drive {
    pub pending_ms: u64,
    pub overflow: bool,
    /// This writer cannot accept more samples. A second WAV may still be live.
    pub failed: bool,
    /// Estimated WAV time after leaving headroom for outstanding writes.
    /// Only reported near the reserve. None also covers an unavailable probe.
    pub low_seconds: Option<u64>,
}

impl Drive {
    pub(crate) fn protect_master(self) -> bool {
        self.dry_stop_reason().is_some()
    }

    pub(crate) fn dry_stop_reason(self) -> Option<&'static str> {
        if self.overflow {
            Some("master_overflow")
        } else if self.failed {
            Some("master_failed")
        } else if self.low_seconds.is_some() {
            Some("master_low_space")
        } else if self.pending_ms >= 1000 {
            Some("master_backlog")
        } else {
            None
        }
    }

    pub fn slow(self) -> bool {
        self.pending_ms >= 5000
    }
}

fn wav_seconds(bytes: u64, format: Format) -> u64 {
    let bytes_per_second = u64::from(format.rate) * u64::from(format.channels) * 3;
    bytes.saturating_sub(MARGIN) / bytes_per_second
}

fn budget(bytes: u64, format: Format) -> Option<u64> {
    let seconds = wav_seconds(bytes, format);
    (seconds <= RESERVE_SECONDS).then_some(seconds)
}

/// Snapshot of a short write test. Does not reserve capacity or estimate video size.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct FolderCheck {
    volume: u64,
    pub free_bytes: Option<u64>,
    pub wav_seconds: Option<u64>,
}

impl FolderCheck {
    pub fn low(self) -> bool {
        self.wav_seconds.is_some_and(|n| n <= RESERVE_SECONDS)
    }

    pub fn combined_seconds(
        self,
        video_bps: u32,
        format: Option<Format>,
        dry_channels: u32,
    ) -> Option<u64> {
        self.free_bytes
            .and_then(|bytes| recording_seconds(bytes, video_bps, format, dry_channels))
    }

    pub fn still_mounted(self, dir: &Path) -> bool {
        crate::backup::volume(dir) == Some(self.volume)
    }
}

pub fn combined_bytes_per_sec(video_bps: u32, format: Option<Format>, dry_channels: u32) -> u64 {
    let video = u64::from(video_bps) / 8;
    let audio = format.filter(|f| f.valid()).map_or(0, |f| {
        u64::from(f.rate) * (u64::from(f.channels) + u64::from(dry_channels)) * 3
    });
    video.saturating_add(audio)
}

pub fn recording_seconds(
    free_bytes: u64,
    video_bps: u32,
    format: Option<Format>,
    dry_channels: u32,
) -> Option<u64> {
    let bps = combined_bytes_per_sec(video_bps, format, dry_channels);
    (bps > 0).then(|| free_bytes.saturating_sub(MARGIN) / bps)
}

/// Measure sustained sequential write speed using non-compressible 1 MiB blocks
/// inside a private subdirectory that is always removed after probing.
pub fn qualify_drive(
    dir: &Path,
    total_bytes_per_sec: u64,
) -> Result<DriveQualification, &'static str> {
    qualify_drive_sized(dir, QUALIFY_DEFAULT_BYTES, total_bytes_per_sec)
}

pub fn qualify_drive_sized(
    dir: &Path,
    probe_bytes: usize,
    total_bytes_per_sec: u64,
) -> Result<DriveQualification, &'static str> {
    use std::{fs, io::Write, time::Instant};
    const UNAVAILABLE: &str = "Folder unavailable. Reconnect the drive or change folder.";
    const WRITE: &str = "Cannot save here. Choose a writable folder.";
    if probe_bytes == 0 {
        return Err("Invalid benchmark probe size.");
    }
    let volume = crate::backup::volume(dir).ok_or(UNAVAILABLE)?;
    let Some(free) = available(dir) else {
        return Err(UNAVAILABLE);
    };
    if free < (probe_bytes as u64).saturating_add(MARGIN) {
        return Err("Not enough free space to benchmark this drive.");
    }
    let scratch = crate::take::unique_dir(dir, ".studio-speed-check".into()).map_err(|_| WRITE)?;
    let path = scratch.join("probe");

    // Deterministic non-compressible pattern so filesystem compression does not skew writes.
    let chunk_cap = probe_bytes.min(1024 * 1024);
    let mut block = vec![0u8; chunk_cap];
    let mut state = 0x9e37_79b9u32;
    for byte in &mut block {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *byte = state as u8;
    }

    let started = Instant::now();
    let write_res = match crate::take::new_file(&path) {
        Ok(mut file) => {
            let mut remaining = probe_bytes;
            let mut io_res = Ok(());
            while remaining > 0 {
                let n = remaining.min(block.len());
                if let Err(e) = file.write_all(&block[..n]) {
                    io_res = Err(e);
                    break;
                }
                remaining -= n;
            }
            if io_res.is_ok() {
                io_res = file.sync_all();
            }
            drop(file);
            let removed = fs::remove_file(&path);
            io_res.and(removed)
        }
        Err(e) => Err(e),
    };
    let _ = fs::remove_dir(&scratch);
    write_res.map_err(|_| WRITE)?;
    if crate::backup::volume(dir) != Some(volume) {
        return Err(UNAVAILABLE);
    }

    let elapsed = started.elapsed();
    let elapsed_ms = elapsed.as_millis().max(1) as u64;
    let sustained_mb_per_sec =
        (probe_bytes as f64) / (elapsed.as_secs_f64().max(1e-6) * 1_000_000.0);
    let required_mb_per_sec = (total_bytes_per_sec as f64 * 1.5) / 1_000_000.0;
    let speed_class = SpeedClass::from_mb_per_sec(sustained_mb_per_sec);
    Ok(DriveQualification {
        bytes_written: probe_bytes as u64,
        elapsed_ms,
        sustained_mb_per_sec,
        speed_class,
        meets_target: sustained_mb_per_sec >= required_mb_per_sec,
        required_mb_per_sec,
    })
}

/// Run off the capture and UI threads. Exercise the same private subdirectory,
/// exclusive creation and sync operations as a take. No captured samples.
pub fn check_folder(dir: &Path, format: Option<Format>) -> Result<FolderCheck, &'static str> {
    use std::{fs, io::Write};
    const UNAVAILABLE: &str = "Folder unavailable. Reconnect the drive or change folder.";
    const WRITE: &str = "Cannot save here. Choose a writable folder.";
    let volume = crate::backup::volume(dir).ok_or(UNAVAILABLE)?;
    let scratch = crate::take::unique_dir(dir, ".studio-write-check".into()).map_err(|_| WRITE)?;
    let path = scratch.join("probe");
    let result = match crate::take::new_file(&path) {
        Ok(mut file) => {
            let wrote = file.write_all(&[0; 4096]).and_then(|()| file.sync_all());
            drop(file);
            let removed = fs::remove_file(&path);
            wrote.and(removed)
        }
        Err(e) => Err(e),
    };
    // Never recursively remove anything a different process may have added.
    fs::remove_dir(&scratch).map_err(|_| "Could not remove the test folder. Check the drive.")?;
    result.map_err(|_| WRITE)?;
    let free_bytes = available(dir);
    let check = FolderCheck {
        volume,
        free_bytes,
        wav_seconds: free_bytes
            .zip(format.filter(|f| f.valid()))
            .map(|(bytes, f)| wav_seconds(bytes, f)),
    };
    check.still_mounted(dir).then_some(check).ok_or(UNAVAILABLE)
}

pub(crate) fn low(dir: &Path, format: Format) -> Option<u64> {
    budget(available(dir)?, format)
}

/// Check before creating any movie files or starting a publisher. A failed
/// probe is inconclusive. Opening and writing the actual files still matters.
pub fn check_movie_space(dir: &Path, format: Option<Format>) -> Result<(), &'static str> {
    if format.is_some_and(|f| f.valid() && low(dir, f).is_some()) {
        return Err("Low space for video and sound. Choose another drive or use Record audio.");
    }
    Ok(())
}

/// Check combined video + WAV + dry-stem free space against the reserve floor.
pub fn check_combined_space(
    dir: &Path,
    video_bps: u32,
    format: Option<Format>,
    dry_channels: u32,
) -> Result<Option<u64>, &'static str> {
    let Some(free) = available(dir) else {
        return Ok(None);
    };
    let secs = recording_seconds(free, video_bps, format, dry_channels);
    if secs.is_some_and(|s| s <= RESERVE_SECONDS) {
        return Err("Low space for video and sound. Choose another drive or use Record audio.");
    }
    Ok(secs)
}

#[cfg(unix)]
fn available(dir: &Path) -> Option<u64> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let name = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut out = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: name lives through this call. Only success initialises out.
    let stats = unsafe {
        if libc::statvfs(name.as_ptr(), out.as_mut_ptr()) != 0 {
            return None;
        }
        out.assume_init()
    };
    #[cfg(target_os = "macos")]
    let blocks = u64::from(stats.f_bavail);
    #[cfg(not(target_os = "macos"))]
    let blocks: u64 = stats.f_bavail;
    let unit: u64 = stats.f_frsize;
    (unit > 0).then(|| blocks.saturating_mul(unit))
}

#[cfg(windows)]
fn available(dir: &Path) -> Option<u64> {
    use std::{os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let name: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut bytes = 0;
    // SAFETY: the path is NUL-terminated and the optional totals are omitted.
    let ok = unsafe { GetDiskFreeSpaceExW(name.as_ptr(), &mut bytes, null_mut(), null_mut()) };
    (ok != 0).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_removes_only_its_own_probe_and_rechecks_the_volume() {
        use std::fs;
        let dir =
            crate::take::unique_dir(&std::env::temp_dir(), "studio-probe-test".into()).unwrap();
        let old = dir.join(".studio-write-check");
        fs::write(&old, b"keep").unwrap();
        let f = Format {
            rate: 48000,
            channels: 2,
        };
        let check = check_folder(&dir, Some(f)).unwrap();
        assert!(check.still_mounted(&dir));
        assert_eq!(
            check.wav_seconds,
            check.free_bytes.map(|b| wav_seconds(b, f))
        );
        assert_eq!(
            check.low(),
            check.free_bytes.and_then(|b| budget(b, f)).is_some()
        );
        assert_eq!(check_folder(&dir, None).unwrap().wav_seconds, None);
        assert!(check_folder(&old, Some(f)).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(fs::read(&old).unwrap(), b"keep");
        fs::remove_file(old).unwrap();
        fs::remove_dir(&dir).unwrap();
        assert!(!check.still_mounted(&dir));
        assert!(check_folder(&dir, Some(f)).is_err());
    }

    #[test]
    fn reserve_uses_the_actual_wav_format_and_caller_space() {
        for (rate, channels) in [(8000, 1), (44100, 2), (48000, 2), (192000, 2)] {
            let f = Format { rate, channels };
            let second = u64::from(rate) * u64::from(channels) * 3;
            assert_eq!(budget(0, f), Some(0));
            assert_eq!(budget(MARGIN + 900 * second, f), Some(900));
            assert_eq!(budget(MARGIN + 901 * second, f), None);
        }
        assert!(available(&std::env::temp_dir()).is_some());
        assert_eq!(
            available(&std::env::temp_dir().join("studio-no-such-volume")),
            None
        );
    }

    #[test]
    fn speed_class_thresholds_and_requirements() {
        assert_eq!(SpeedClass::from_mb_per_sec(15.0), SpeedClass::BelowV30);
        assert_eq!(SpeedClass::from_mb_per_sec(30.0), SpeedClass::V30);
        assert_eq!(SpeedClass::from_mb_per_sec(65.0), SpeedClass::V60);
        assert_eq!(SpeedClass::from_mb_per_sec(110.0), SpeedClass::V90);
        assert_eq!(SpeedClass::V60.min_mb_per_sec(), 60.0);
        assert_eq!(
            SpeedClass::required_for_bytes_per_sec(5_000_000),
            SpeedClass::V30
        );
        assert_eq!(
            SpeedClass::required_for_bytes_per_sec(25_000_000),
            SpeedClass::V60
        );
        assert_eq!(
            SpeedClass::required_for_bytes_per_sec(50_000_000),
            SpeedClass::V90
        );
    }

    #[test]
    fn qualify_drive_writes_non_compressible_bytes_and_cleans_up() {
        use std::fs;
        let dir =
            crate::take::unique_dir(&std::env::temp_dir(), "studio-qualify-test".into()).unwrap();
        let report = qualify_drive_sized(&dir, 2 * 1024 * 1024, 5_000_000).unwrap();
        assert_eq!(report.bytes_written, 2 * 1024 * 1024);
        assert!(report.elapsed_ms >= 1);
        assert!(report.sustained_mb_per_sec > 0.0);
        assert_eq!(report.required_mb_per_sec, 7.5);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn combined_space_budget_accounts_for_video_wav_and_dry_stems() {
        let f = Format {
            rate: 48000,
            channels: 2,
        };
        let audio_only = combined_bytes_per_sec(0, Some(f), 0);
        let with_video_and_stems = combined_bytes_per_sec(35_000_000, Some(f), 4);
        assert_eq!(audio_only, 288_000);
        assert_eq!(with_video_and_stems, 35_000_000 / 8 + 48000 * 6 * 3);
        let two_gb = 2_000_000_000u64;
        let s_audio = recording_seconds(two_gb, 0, Some(f), 0).unwrap();
        let s_combo = recording_seconds(two_gb, 35_000_000, Some(f), 4).unwrap();
        assert!(s_combo < s_audio);
        assert!(check_combined_space(&std::env::temp_dir(), 35_000_000, Some(f), 0).is_ok());
    }
}
