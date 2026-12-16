//! Serial handoff from the native camera queue. The disk worker owns the
//! files and the capture queue owns timestamp alignment and gap detection.
use crate::MasterStatus;
use std::{
    ffi::c_void,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};
use studio_audio::{Format, WavProgress, WavQueue};

const GAP: &str = "WAV interrupted. Check the mixer and last part.";

pub(crate) struct Master {
    pub progress: WavProgress,
    timing: Arc<AtomicBool>,
}

struct Input {
    queue: WavQueue,
    frames: i64,
    timing: Arc<AtomicBool>,
}

impl Master {
    pub fn start(
        dir: &Path,
        generated: bool,
        backup: Option<&Path>,
    ) -> Result<(Self, *mut c_void), &'static str> {
        let (queue, progress) = WavQueue::camera_with_backup(
            dir,
            Format {
                rate: 48000,
                channels: 2,
            },
            generated,
            backup,
        )?;
        let timing = Arc::new(AtomicBool::new(false));
        let input = Box::new(Input {
            queue,
            frames: 0,
            timing: timing.clone(),
        });
        Ok((Self { progress, timing }, Box::into_raw(input).cast()))
    }

    pub fn status(&self) -> MasterStatus {
        match self.progress.result() {
            Some(Err(msg)) => MasterStatus::Failed(msg),
            Some(Ok(n)) if n == 0 || !self.progress.clean() => MasterStatus::Failed(GAP),
            Some(Ok(n)) if self.timing.load(Relaxed) => MasterStatus::CheckTiming(n),
            Some(Ok(n)) => MasterStatus::Saved(n),
            None => MasterStatus::Writing,
        }
    }
}

// SAFETY: SFMovie serialises calls with the final release. The native block
// is interleaved float32 PCM and lives for this call only. It can be unaligned.
// The return codes are SFPCMResult in Studio.h.
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_pcm(input: *mut Input, pts: i64, data: *const u8, bytes: usize) -> u8 {
    if input.is_null()
        || data.is_null()
        || !(8..=384000).contains(&bytes)
        || !bytes.is_multiple_of(8)
    {
        return 0;
    }
    let input = unsafe { &mut *input };
    // Align the opening buffer once. Never discard a later passage to fix drift.
    let pad = if input.frames == 0 && (1..=12000).contains(&pts) {
        pts as usize
    } else {
        0
    };
    let mut samples = vec![0f32; pad * 2 + bytes / 4];
    unsafe { std::ptr::copy_nonoverlapping(data, samples[pad * 2..].as_mut_ptr().cast(), bytes) };
    if samples.iter().any(|v| !v.is_finite()) {
        return 0;
    }
    if pts.abs_diff(input.frames + pad as i64) > 960 {
        input.timing.store(true, Relaxed);
    }
    input.frames += (samples.len() / 2) as i64;
    match input.queue.push(samples) {
        Err(_) => 0,
        Ok(drive) if drive.low_seconds.is_some() => 3,
        Ok(drive) if drive.slow() => 2,
        Ok(_) => 1,
    }
}

// SAFETY: the native capture queue consumes this unique handle exactly once.
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_pcm_end(owner: *mut Input, clean: bool) {
    if !owner.is_null() {
        let input = unsafe { Box::from_raw(owner) };
        input.queue.close(clean);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aligns_first_buffer_and_flags_missing_audio() {
        for gap in [false, true] {
            let dir =
                std::env::temp_dir().join(format!("studio-master-{}-{gap}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            let (master, owner) = Master::start(&dir, true, None).unwrap();
            let samples = [0.5f32, -0.5];
            unsafe {
                assert!(studio_pcm(owner.cast(), 3, samples.as_ptr().cast(), 8) > 0);
                assert!(
                    studio_pcm(
                        owner.cast(),
                        if gap { 1600 } else { 4 },
                        samples.as_ptr().cast(),
                        8
                    ) > 0
                );
                studio_pcm_end(owner.cast(), true);
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while master.progress.result().is_none() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert_eq!(master.progress.frames(), 5);
            let bytes = std::fs::read(dir.join("Audio-001.wav")).unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert_eq!(
                master.status(),
                if gap {
                    MasterStatus::CheckTiming(5)
                } else {
                    MasterStatus::Saved(5)
                }
            );
            assert_eq!(&bytes[60..78], &[0; 18]);
            assert_eq!(&bytes[78..84], &[0, 0, 64, 0, 0, 192]);
            assert_eq!(&bytes[84..], &[0, 0, 64, 0, 0, 192]);
        }
    }
}
