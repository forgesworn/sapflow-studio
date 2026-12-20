//! Check the selected volume off the capture thread. This is a budget, never
//! an allocation. Another application or a burst of video can consume it.
use crate::Format;
use std::path::Path;

const MARGIN: u64 = 64 << 20;
const RESERVE_SECONDS: u64 = 15 * 60;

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

    pub fn still_mounted(self, dir: &Path) -> bool {
        crate::backup::volume(dir) == Some(self.volume)
    }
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
}
