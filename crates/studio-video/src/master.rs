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
use studio_audio::{
    WavProgress, WavQueue,
    programme::{Control, Extras, Mixer},
};

/// Owned by SFCamera. The serial queue reuses both allocations and copies
/// the output to CoreMedia before asking for the next block.
pub(crate) struct Bus {
    mixer: Mixer,
    raw: Vec<f32>,
    stereo: Vec<f32>,
}

impl Bus {
    pub fn into_owner(mixer: Mixer) -> *mut c_void {
        Box::into_raw(Box::new(Self {
            mixer,
            raw: Vec::new(),
            stereo: Vec::new(),
        }))
        .cast()
    }
}

// SAFETY: SFCamera serialises this call with studio_pcm, studio_pcm_end
// and studio_mix_end. CoreMedia owns the possibly unaligned source bytes.
// The returned stereo pointer remains valid until the next call or release.
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_mix(
    owner: *mut Bus,
    master: *mut Input,
    recording: bool,
    data: *const u8,
    channels: u32,
    frames: usize,
    reset: *mut bool,
) -> *const f32 {
    let fail = std::ptr::null();
    if owner.is_null()
        || data.is_null()
        || reset.is_null()
        || !(1..=64).contains(&channels)
        || !(1..=48000).contains(&frames)
    {
        return fail;
    }
    let bus = unsafe { &mut *owner };
    let count = frames * channels as usize;
    bus.raw.resize(count, 0.);
    unsafe { std::ptr::copy_nonoverlapping(data, bus.raw.as_mut_ptr().cast(), count * 4) };
    let extras = unsafe { master.as_mut() }.and_then(|input| input.extras.as_mut());
    let Ok(changed) = bus.mixer.process(
        &bus.raw,
        channels as u16,
        48000,
        &mut bus.stereo,
        recording,
        extras,
    ) else {
        return fail;
    };
    unsafe { *reset = changed };
    bus.stereo.as_ptr()
}

// SAFETY: consumes the unique bus once after the final callback.
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_mix_end(owner: *mut Bus) {
    if !owner.is_null() {
        drop(unsafe { Box::from_raw(owner) });
    }
}

const GAP: &str = "WAV interrupted. Check the mixer and last part.";

pub(crate) struct Master {
    pub progress: WavProgress,
    timing: Arc<AtomicBool>,
}

struct Input {
    queue: WavQueue,
    extras: Option<Extras>,
    frames: i64,
    timing: Arc<AtomicBool>,
}

impl Master {
    pub fn start(
        dir: &Path,
        generated: bool,
        backup: Option<&Path>,
        mix: &mut Control,
    ) -> Result<(Self, *mut c_void), &'static str> {
        let (queue, progress, extras) = mix.open_recording(dir, generated, backup)?;
        let timing = Arc::new(AtomicBool::new(false));
        let input = Box::new(Input {
            queue,
            extras,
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
        Ok(drive) => {
            if let Some(extras) = &mut input.extras {
                extras.accepted(drive, pad, bytes / 8);
            }
            if drive.low_seconds.is_some() {
                3
            } else if drive.slow() {
                2
            } else {
                1
            }
        }
    }
}

// SAFETY: the native capture queue consumes this unique handle exactly once.
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_pcm_end(owner: *mut Input, clean: bool) {
    if !owner.is_null() {
        let mut input = unsafe { Box::from_raw(owner) };
        input.queue.close(clean);
        if let Some(mut extras) = input.extras.take() {
            extras.close(clean);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unexpected_end_drains_both_wavs_without_marking_either_take_complete() {
        let dir = std::env::temp_dir().join(format!("studio-interrupted-{}", std::process::id()));
        let copy = dir.join("secondary");
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&copy).unwrap();
        let (mut mix, mut processor) = studio_audio::programme::programme();
        processor
            .process(&[0.; 2], 2, 48000, &mut Vec::new(), false, None)
            .unwrap();
        let (master, owner) = Master::start(&dir, false, Some(&copy), &mut mix).unwrap();
        let samples = [0.125f32, -0.25].repeat(1027);
        // SAFETY: the same serial caller owns every buffer and consumes the
        // native handle exactly once, as for a capture interruption.
        unsafe {
            for i in 0..3 {
                assert_ne!(
                    studio_pcm(
                        owner.cast(),
                        i * 1027,
                        samples.as_ptr().cast(),
                        samples.len() * 4
                    ),
                    0
                );
            }
            studio_pcm_end(owner.cast(), false);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !master.progress.finished() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let primary = std::fs::read(dir.join("Audio-001.wav")).unwrap();
        let secondary = std::fs::read(copy.join("Audio-001.wav")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(master.status(), MasterStatus::Failed(GAP));
        let backup = master.progress.backup().unwrap();
        assert!(!backup.saved());
        assert_eq!(backup.frames, 3081);
        assert_eq!(master.progress.frames(), 3081);
        assert_eq!(primary.len(), 60 + 3081 * 6);
        assert_eq!(
            u32::from_le_bytes(primary[56..60].try_into().unwrap()),
            3081 * 6
        );
        assert!(secondary == primary);
        assert!(
            primary[60..]
                .chunks_exact(6)
                .all(|s| s == [0, 0, 16, 0, 0, 224])
        );
    }

    #[test]
    fn aligns_first_buffer_and_flags_missing_audio() {
        for gap in [false, true] {
            let dir =
                std::env::temp_dir().join(format!("studio-master-{}-{gap}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            let (mut mix, mut processor) = studio_audio::programme::programme();
            processor
                .process(&[0., 0.], 2, 48000, &mut Vec::new(), false, None)
                .unwrap();
            let (master, owner) = Master::start(&dir, true, None, &mut mix).unwrap();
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
