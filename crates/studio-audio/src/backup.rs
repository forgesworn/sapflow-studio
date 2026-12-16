//! Pin the operator's choice to a mounted volume. This distinguishes file
//! systems, not physical spindles or USB enclosures.
use std::path::{Path, PathBuf};

const MISSING: &str = "Cannot find the backup drive. Reconnect it or choose another folder.";
const SAME: &str = "Choose a different volume for the WAV backup, or remove the backup.";
pub const UNWRITABLE: &str =
    "Cannot start the WAV backup. Choose a writable folder with free space.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupFolder {
    path: PathBuf,
    volume: u64,
}

impl BackupFolder {
    pub fn select(path: PathBuf) -> Result<Self, &'static str> {
        let volume = volume(&path).ok_or(MISSING)?;
        Ok(Self { path, volume })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn check(&self, primary: &Path) -> Result<(), &'static str> {
        if volume(&self.path) != Some(self.volume) {
            return Err(MISSING);
        }
        if volume(primary).ok_or("Cannot check the main recording folder.")? == self.volume {
            return Err(SAME);
        }
        Ok(())
    }

    pub fn create(&self, primary: &Path) -> Result<PathBuf, &'static str> {
        self.check(primary)?;
        let name = primary.file_name().ok_or(UNWRITABLE)?.to_string_lossy();
        let dir = crate::take::unique_dir(&self.path, format!("WAV backup - {name}"))
            .map_err(|_| UNWRITABLE)?;
        if volume(&dir) != Some(self.volume) {
            return Err(MISSING);
        }
        Ok(dir)
    }
}

#[cfg(unix)]
pub(crate) fn volume(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let info = path.metadata().ok()?;
    info.is_dir().then_some(info.dev())
}

#[cfg(windows)]
pub(crate) fn volume(path: &Path) -> Option<u64> {
    use std::{
        fs::OpenOptions,
        mem::MaybeUninit,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    };
    // Follow mount points and junctions to the actual directory.
    let folder = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    if !folder.metadata().ok()?.is_dir() {
        return None;
    }
    let mut info = MaybeUninit::uninit();
    // SAFETY: the handle stays open and success initialises the result.
    unsafe {
        if GetFileInformationByHandle(folder.as_raw_handle(), info.as_mut_ptr()) == 0 {
            return None;
        }
        Some(u64::from(info.assume_init().dwVolumeSerialNumber))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_same_volume_and_missing_or_replaced_destination() {
        let parent = std::env::temp_dir();
        let dir = crate::take::unique_dir(&parent, "studio-volume-test".to_owned()).unwrap();
        let mut backup = BackupFolder::select(dir.clone()).unwrap();
        assert_eq!(backup.check(&parent), Err(SAME));
        backup.volume ^= 1;
        assert_eq!(backup.check(&parent), Err(MISSING));
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(backup.check(&parent), Err(MISSING));
    }
}
