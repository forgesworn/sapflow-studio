//! Serial handoff from the native camera queue. The disk worker owns the
//! files and the capture queue owns timestamp alignment and gap detection.
#[cfg(test)]
use crate::clock;
use crate::{
    MasterStatus,
    clock::{ClockObserver, ClockTracker},
};
use std::{ffi::c_void, path::Path, time::Duration};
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

// A missing microphone clock observation still represents a whole
// buffer. Its first sample cannot be newer than that. The mixer also
// applies this floor to valid timestamps shorter than a full buffer.
fn monitor_age(delivery_us: i64, frames: usize) -> Duration {
    u64::try_from(delivery_us).map_or_else(
        |_| Duration::from_secs_f64(frames as f64 / 48_000.),
        Duration::from_micros,
    )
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
    delivery_us: i64,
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
    let extras = unsafe { master.as_mut() }.and_then(|input| {
        // Timer lateness protects headphones, but is not a microphone
        // measurement. Neither is the fallback for an unusable timestamp.
        if !input.generated {
            input.clock.stage_delivery(delivery_us);
        }
        input.extras.as_mut()
    });
    let Ok(changed) = bus.mixer.process_timed(
        &bus.raw,
        studio_audio::Format {
            channels: channels as u16,
            rate: 48000,
        },
        &mut bus.stereo,
        recording,
        extras,
        Some(monitor_age(delivery_us, frames)),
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
    clock: ClockObserver,
}

struct Input {
    queue: WavQueue,
    extras: Option<Extras>,
    clock: ClockTracker,
    generated: bool,
}

impl Input {
    fn push_prepared(
        &mut self,
        pts: i64,
        pad: usize,
        samples: Vec<f32>,
        block_frames: usize,
    ) -> u8 {
        if samples.iter().any(|v| !v.is_finite()) {
            return 0;
        }
        match self.queue.push(samples) {
            Err(_) => 0,
            Ok(drive) => {
                self.clock.observe_accepted(pts, pad, block_frames);
                if let Some(extras) = &mut self.extras {
                    extras.accepted(drive, pad, block_frames);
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

    #[cfg(test)]
    fn push_pcm_frames(&mut self, pts: i64, stereo: &[f32]) -> u8 {
        let bytes = stereo.len().saturating_mul(4);
        if !(8..=384000).contains(&bytes) || !bytes.is_multiple_of(8) {
            return 0;
        }
        let pad = self.clock.opening_pad(pts);
        let mut samples = Vec::with_capacity(pad * 2 + stereo.len());
        samples.resize(pad * 2, 0.0);
        samples.extend_from_slice(stereo);
        self.push_prepared(pts, pad, samples, bytes / 8)
    }

    fn finish(mut self, clean: bool) {
        // Signal clock report close first without blocking so it flushes
        // alongside WAV finalisation.
        self.clock.finish(clean);
        self.queue.close(clean);
        if let Some(mut extras) = self.extras.take() {
            extras.close(clean);
        }
    }
}

impl Master {
    pub fn start(
        dir: &Path,
        generated: bool,
        backup: Option<&Path>,
        mix: &mut Control,
    ) -> Result<(Self, *mut c_void), &'static str> {
        let (queue, progress, extras) = mix.open_recording(dir, generated, backup)?;
        let (clock_observer, clock_tracker) = ClockTracker::start(dir, backup);
        let input = Box::new(Input {
            queue,
            extras,
            clock: clock_tracker,
            generated,
        });
        Ok((
            Self {
                progress,
                clock: clock_observer,
            },
            Box::into_raw(input).cast(),
        ))
    }

    #[cfg(test)]
    fn open_for_test(
        dir: &Path,
        generated: bool,
        backup: Option<&Path>,
        mix: &mut Control,
        primary_cfg: clock::SinkConfig,
        backup_cfg: clock::SinkConfig,
        wait_timeout: std::time::Duration,
    ) -> Result<(Self, Input), &'static str> {
        let (queue, progress, extras) = mix.open_recording(dir, generated, backup)?;
        let (clock_observer, clock_tracker) =
            ClockTracker::start_with_config(dir, backup, primary_cfg, backup_cfg, wait_timeout);
        Ok((
            Self {
                progress,
                clock: clock_observer,
            },
            Input {
                queue,
                extras,
                clock: clock_tracker,
                generated,
            },
        ))
    }

    pub fn backup_clock_warning(&self) -> bool {
        self.clock.backup_warning()
    }

    // Finalisation covers both WAVs and both reports. An error on the
    // primary must be visible before the independent backup closes.
    pub fn pending(&self) -> bool {
        !self.progress.finished() || self.clock.pending()
    }

    pub fn poll_status(&self) -> MasterStatus {
        if let Some(Err(message)) = self.progress.result() {
            return MasterStatus::Failed(message);
        }
        if self.pending() {
            MasterStatus::Writing
        } else {
            self.status()
        }
    }

    fn status(&self) -> MasterStatus {
        let Some(result) = self.progress.result() else {
            return MasterStatus::Writing;
        };
        match result {
            Err(msg) => {
                self.clock.wait_if_closing();
                MasterStatus::Failed(msg)
            }
            Ok(n) if n == 0 || !self.progress.clean() => {
                self.clock.wait_if_closing();
                MasterStatus::Failed(GAP)
            }
            Ok(n) => {
                if self.clock.wait_and_check() {
                    MasterStatus::CheckTiming(n)
                } else {
                    MasterStatus::Saved(n)
                }
            }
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
    let pad = input.clock.opening_pad(pts);
    let mut samples = vec![0f32; pad * 2 + bytes / 4];
    unsafe { std::ptr::copy_nonoverlapping(data, samples[pad * 2..].as_mut_ptr().cast(), bytes) };
    input.push_prepared(pts, pad, samples, bytes / 8)
}

// SAFETY: the native capture queue consumes this unique handle exactly once.
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_pcm_end(owner: *mut Input, clean: bool) {
    if !owner.is_null() {
        let input = unsafe { Box::from_raw(owner) };
        input.finish(clean);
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

    static NEXT_MASTER_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = NEXT_MASTER_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "studio-master-clock-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn ready_programme() -> (Control, Mixer) {
        let (mix, mut processor) = studio_audio::programme::programme();
        processor
            .process(&[0., 0.], 2, 48000, &mut Vec::new(), false, None)
            .unwrap();
        (mix, processor)
    }

    fn wait_wav(master: &Master) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !master.progress.finished() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn pattern_clock(pressure: bool, paced: bool) -> Vec<u8> {
        unsafe extern "C" {
            fn sf_pattern_clock_selftest(
                bus: *mut c_void,
                master: *mut c_void,
                pressure: bool,
                paced: bool,
            ) -> bool;
        }
        let dir = TempDir::new("monitor-clock");
        let (mut mix, processor) = ready_programme();
        let (master, owner) = Master::start(dir.path(), true, None, &mut mix).unwrap();
        #[cfg(feature = "audit-encoder")]
        let monitor = paced.then(|| mix.audit_monitor().unwrap());
        let mut bus = Bus {
            mixer: processor,
            raw: Vec::new(),
            stereo: Vec::new(),
        };
        // SAFETY: The synchronous test borrows the bus for the duration of
        // this call only and consumes the master through the usual stop path.
        let accurate = unsafe {
            sf_pattern_clock_selftest(std::ptr::from_mut(&mut bus).cast(), owner, pressure, paced)
        };
        #[cfg(feature = "audit-encoder")]
        if let Some(monitor) = monitor {
            let report = monitor.finish().unwrap();
            println!("Overloaded picture clock {report:?}");
            assert!(report.verified(192000, 192000));
        }
        wait_wav(&master);
        assert!(accurate, "picture timestamps or omission counts changed");
        assert_eq!(master.status(), MasterStatus::Saved(120 * 1600));
        std::fs::read(dir.path().join("Audio-001.wav")).unwrap()
    }

    #[test]
    fn missing_native_timestamp_still_ages_the_first_sample_by_the_buffer_span() {
        // A 149 ms block is just below the single-callback refusal.
        // Another 110 ms on the output side would make its start stale.
        assert_eq!(monitor_age(-1, 7152), Duration::from_millis(149));
        assert_eq!(monitor_age(-1, 480), Duration::from_millis(10));
        // A valid microphone timestamp already includes the block.
        assert_eq!(monitor_age(190_000, 7152), Duration::from_millis(190));
    }

    #[test]
    fn stopping_a_late_pattern_from_its_first_picture_never_replays_the_debt() {
        unsafe extern "C" {
            fn sf_pattern_stop_selftest(
                bus: *mut c_void,
                master: *mut c_void,
                late_us: i64,
            ) -> bool;
        }
        let mut reference = None;
        for late_us in [0, 120_000, 220_000] {
            let dir = TempDir::new("monitor-stop");
            let (mut mix, processor) = ready_programme();
            let (master, owner) = Master::start(dir.path(), true, None, &mut mix).unwrap();
            #[cfg(feature = "audit-encoder")]
            let monitor = mix.audit_monitor().unwrap();
            let mut bus = Bus {
                mixer: processor,
                raw: Vec::new(),
                stereo: Vec::new(),
            };
            // SAFETY: The fixture borrows the bus on a serial queue,
            // consumes the master on close and waits for capture to end.
            let stopped = unsafe {
                sf_pattern_stop_selftest(std::ptr::from_mut(&mut bus).cast(), owner, late_us)
            };
            #[cfg(feature = "audit-encoder")]
            {
                // 220 ms late plus a 33.3 ms block is already stale.
                if late_us == 220_000 {
                    let error = monitor.finish().expect_err("stale first sample");
                    assert!(error.starts_with("Monitoring stopped"), "{error}");
                } else {
                    let report = monitor.finish().expect("fresh input remains safe");
                    assert_eq!(report.queued_frames, 1600);
                }
            }
            wait_wav(&master);
            assert!(stopped, "wrote catch-up audio after stop at {late_us} us");
            assert_eq!(master.status(), MasterStatus::Saved(1600));
            let pcm = wav_pcm_bytes(dir.path());
            assert_eq!(pcm.len(), 1600 * 6);
            assert!(pcm.iter().any(|&b| b != 0));
            assert_eq!(&pcm, reference.get_or_insert_with(|| pcm.clone()));
            let clock = parse_clock_log(&dir.path().join(clock::FILE_NAME), &[dir.path()]);
            assert_eq!(clock.last().unwrap()["microphone_delivery_buffers"], 0);
        }
    }

    #[test]
    fn generated_overload_sheds_raw_pictures_and_preserves_every_pcm_sample() {
        let expected = pattern_clock(false, false);
        let actual = pattern_clock(true, false);
        assert_eq!(actual.len(), 60 + 192000 * 6);
        assert!(actual == expected, "overload changed the master WAV");
    }

    #[cfg(feature = "audit-encoder")]
    #[test]
    #[ignore = "four seconds of generated stereo on a silent 10 ms playback clock"]
    fn silent_monitor_follows_generated_audio_through_sustained_picture_overload() {
        let expected = pattern_clock(false, false);
        assert!(pattern_clock(true, true) == expected);
    }

    fn check_capture_clock(jump_ns: i64, shared: bool, delta: i64) {
        unsafe extern "C" {
            fn sf_capture_clock_selftest(
                bus: *mut c_void,
                master: *mut c_void,
                jump_ns: i64,
                shared: bool,
            ) -> bool;
        }
        let dir = TempDir::new("native-clock");
        let (mut mix, processor) = ready_programme();
        let (master, owner) = Master::start(dir.path(), false, None, &mut mix).unwrap();
        let bus = Bus::into_owner(processor);
        // SAFETY: the native fixture consumes both unique handles on its
        // serial queue and closes them through the regular shutdown path.
        let accepted = unsafe { sf_capture_clock_selftest(bus, owner, jump_ns, shared) };
        wait_wav(&master);
        assert!(accepted, "capture lost the raw camera clock");
        let frames = 120 * 512;
        let jump = delta != 0;
        assert_eq!(
            master.status(),
            if jump {
                MasterStatus::CheckTiming(frames)
            } else {
                MasterStatus::Saved(frames)
            }
        );
        let pcm = wav_pcm_bytes(dir.path());
        assert_eq!(pcm.len(), frames as usize * 6);
        for block in pcm.chunks_exact(512 * 6) {
            assert_eq!(&block[..6], &[0, 0, 32, 0, 0, 224]);
            assert!(block[6..].iter().all(|byte| *byte == 0));
        }
        let lines = parse_clock_log(&dir.path().join(clock::FILE_NAME), &[dir.path()]);
        assert_eq!(lines.len(), if jump { 4 } else { 2 });
        assert_eq!(lines.last().unwrap()["events_dropped"], 0);
        let delivery = lines.last().unwrap();
        let observed = if jump_ns > 12_000_000 { 119 } else { 120 };
        assert_eq!(delivery["microphone_delivery_buffers"], observed);
        assert_eq!(
            delivery["max_first_sample_age_us"],
            if delta < 0 { 862_000 } else { 12_000 }
        );
        assert_eq!(delivery["over_250ms_buffers"], u64::from(delta < 0));
        if jump {
            assert_eq!(lines[1]["delta_frames"], delta);
            assert_eq!(lines[2]["delta_frames"], -delta);
        }
    }

    #[test]
    fn nanosecond_capture_clock_never_invents_a_sample_gap() {
        check_capture_clock(0, false, 0);
        check_capture_clock(20_833, false, 1);
    }

    #[test]
    fn capture_clock_jump_is_audited_without_losing_camera_frames() {
        // A future stamp cannot be measured on the microphone clock.
        check_capture_clock(20_000_000, true, 960);
        check_capture_clock(-850_000_000, false, -40_800);
        check_capture_clock(-850_000_000, true, -40_800);
    }

    fn parse_clock_log(path: &Path, forbidden_paths: &[&Path]) -> Vec<serde_json::Value> {
        let raw = std::fs::read_to_string(path).unwrap();
        assert!(raw.ends_with('\n'));
        for forbidden in forbidden_paths {
            let text = forbidden.to_string_lossy();
            assert!(!raw.contains(text.as_ref()), "Path leaked into clock log");
        }
        let lines: Vec<serde_json::Value> = raw
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect();
        for line in &lines {
            let obj = line.as_object().unwrap();
            for (key, value) in obj {
                match key.as_str() {
                    "kind" => assert!(matches!(
                        value.as_str(),
                        Some(
                            "header"
                                | "opening_pad"
                                | "discontinuity"
                                | "invalid_pts"
                                | "pts_resumed"
                                | "finish"
                        )
                    )),
                    "scope" => assert_eq!(value.as_str(), Some("mac-master-pcm-clock")),
                    "quality" => assert!(matches!(
                        value.as_str(),
                        Some("clean" | "check_timing" | "interrupted" | "empty")
                    )),
                    _ => assert!(
                        value.is_i64() || value.is_u64() || value.is_boolean(),
                        "Unexpected non-count field {key}: {value}"
                    ),
                }
            }
        }
        lines
    }

    fn wav_pcm_bytes(dir: &Path) -> Vec<u8> {
        let bytes = std::fs::read(dir.join("Audio-001.wav")).unwrap();
        let data_len = u32::from_le_bytes(bytes[56..60].try_into().unwrap()) as usize;
        assert_eq!(bytes.len(), 60 + data_len);
        bytes[60..].to_vec()
    }

    #[test]
    fn clean_take_writes_private_clock_log_for_primary_and_backup() {
        let dir = TempDir::new("clean");
        let backup = dir.path().join("backup");
        std::fs::create_dir(&backup).unwrap();
        let (mut mix, _processor) = ready_programme();
        let (master, mut input) = Master::open_for_test(
            dir.path(),
            true,
            Some(&backup),
            &mut mix,
            clock::SinkConfig::default(),
            clock::SinkConfig::default(),
            std::time::Duration::from_secs(2),
        )
        .unwrap();

        let block = [0.25f32, -0.25].repeat(256);
        assert_eq!(master.status(), MasterStatus::Writing);
        assert!(input.push_pcm_frames(0, &block) > 0);
        assert!(input.push_pcm_frames(256, &block) > 0);
        assert!(input.push_pcm_frames(512, &block) > 0);
        input.finish(true);

        wait_wav(&master);
        assert_eq!(master.status(), MasterStatus::Saved(768));

        let backup_status = master.progress.backup().unwrap();
        assert!(backup_status.saved());
        assert_eq!(backup_status.frames, 768);
        assert_eq!(wav_pcm_bytes(dir.path()), wav_pcm_bytes(&backup));

        for folder in [dir.path(), backup.as_path()] {
            let log_path = folder.join(clock::FILE_NAME);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
            }
            let lines = parse_clock_log(&log_path, &[dir.path(), backup.as_path()]);
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[0]["kind"], "header");
            assert_eq!(lines[0]["version"], 1);
            assert_eq!(lines[0]["sample_rate"], 48_000);
            assert_eq!(lines[0]["channels"], 2);
            assert_eq!(lines[0]["max_opening_pad_frames"], 12_000);
            assert_eq!(lines[0]["queue_capacity"], clock::DEFAULT_QUEUE_CAPACITY);
            assert_eq!(lines[1]["kind"], "finish");
            assert_eq!(lines[1]["quality"], "clean");
            assert_eq!(lines[1]["clean_close"], true);
            assert_eq!(lines[1]["check_timing"], false);
            assert_eq!(lines[1]["total_frames"], 768);
            assert_eq!(lines[1]["actual_frames"], 768);
            assert_eq!(lines[1]["opening_pad_frames"], 0);
            assert_eq!(lines[1]["buffers"], 3);
            assert_eq!(lines[1]["discontinuities"], 0);
            assert_eq!(lines[1]["events_logged"], 0);
            assert_eq!(lines[1]["events_dropped"], 0);
            assert_eq!(lines[1]["overflowed"], false);
        }
    }

    #[test]
    fn single_sample_discontinuities_retain_pcm_without_filler_and_flag_check_timing() {
        let dir = TempDir::new("one-sample");
        let (mut mix, _processor) = ready_programme();
        let (master, mut input) = Master::open_for_test(
            dir.path(),
            true,
            None,
            &mut mix,
            clock::SinkConfig::default(),
            clock::SinkConfig::default(),
            std::time::Duration::from_secs(2),
        )
        .unwrap();

        let block_a = [0.5f32, -0.5];
        let block_b = [0.25f32, -0.25];
        let block_c = [0.125f32, -0.125];
        // Opening pad of 3 frames (actual PCM at WAV frame 3, expected next PTS = 4).
        assert!(input.push_pcm_frames(3, &block_a) > 0);
        // 1-sample positive gap: expected 4, observed 5 (delta +1). No filler added.
        assert!(input.push_pcm_frames(5, &block_b) > 0);
        // Contiguous after the gap: expected 6, observed 6 (delta 0).
        assert!(input.push_pcm_frames(6, &block_c) > 0);
        // 1-sample negative overlap: expected 7, observed 6 (delta -1). All PCM retained.
        assert!(input.push_pcm_frames(6, &block_a) > 0);
        input.finish(true);

        wait_wav(&master);
        assert_eq!(master.status(), MasterStatus::CheckTiming(7));
        assert_eq!(master.progress.frames(), 7);

        // Verify exact WAV bytes: 3 silent pad frames + 4 actual PCM frames, zero later filler.
        let pcm = wav_pcm_bytes(dir.path());
        assert_eq!(pcm.len(), 7 * 6);
        assert_eq!(&pcm[0..18], &[0; 18]);
        assert_eq!(&pcm[18..24], &[0, 0, 64, 0, 0, 192]);
        assert_eq!(&pcm[24..30], &[0, 0, 32, 0, 0, 224]);
        assert_eq!(&pcm[30..36], &[0, 0, 16, 0, 0, 240]);
        assert_eq!(&pcm[36..42], &[0, 0, 64, 0, 0, 192]);

        let lines = parse_clock_log(&dir.path().join(clock::FILE_NAME), &[dir.path()]);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[1]["kind"], "opening_pad");
        assert_eq!(lines[1]["wav_frame"], 0);
        assert_eq!(lines[1]["observed_pts"], 3);
        assert_eq!(lines[1]["pad_frames"], 3);
        assert_eq!(lines[1]["block_frames"], 1);

        assert_eq!(lines[2]["kind"], "discontinuity");
        assert_eq!(lines[2]["wav_frame"], 4);
        assert_eq!(lines[2]["expected_pts"], 4);
        assert_eq!(lines[2]["observed_pts"], 5);
        assert_eq!(lines[2]["delta_frames"], 1);
        assert_eq!(lines[2]["block_frames"], 1);

        assert_eq!(lines[3]["kind"], "discontinuity");
        assert_eq!(lines[3]["wav_frame"], 6);
        assert_eq!(lines[3]["expected_pts"], 7);
        assert_eq!(lines[3]["observed_pts"], 6);
        assert_eq!(lines[3]["delta_frames"], -1);
        assert_eq!(lines[3]["block_frames"], 1);

        assert_eq!(lines[4]["kind"], "finish");
        assert_eq!(lines[4]["quality"], "check_timing");
        assert_eq!(lines[4]["check_timing"], true);
        assert_eq!(lines[4]["total_frames"], 7);
        assert_eq!(lines[4]["actual_frames"], 4);
        assert_eq!(lines[4]["opening_pad_frames"], 3);
        assert_eq!(lines[4]["buffers"], 4);
        assert_eq!(lines[4]["discontinuities"], 2);
        assert_eq!(lines[4]["gap_events"], 1);
        assert_eq!(lines[4]["overlap_events"], 1);
        assert_eq!(lines[4]["gap_frames"], 1);
        assert_eq!(lines[4]["overlap_frames"], 1);
        assert_eq!(lines[4]["max_abs_delta_frames"], 1);
        assert_eq!(lines[4]["events_logged"], 3);
        assert_eq!(lines[4]["events_dropped"], 0);
        assert_eq!(lines[4]["overflowed"], false);
    }

    #[test]
    fn invalid_timestamps_and_resumption_retain_pcm_and_coalesce_runs() {
        let dir = TempDir::new("invalid-pts");
        let (mut mix, _processor) = ready_programme();
        let (master, mut input) = Master::open_for_test(
            dir.path(),
            true,
            None,
            &mut mix,
            clock::SinkConfig::default(),
            clock::SinkConfig::default(),
            std::time::Duration::from_secs(2),
        )
        .unwrap();

        let block = [0.5f32, -0.5].repeat(4);
        // Start with two consecutive invalid timestamps (no opening pad applied).
        assert!(input.push_pcm_frames(clock::INVALID_PTS, &block) > 0);
        assert!(input.push_pcm_frames(clock::INVALID_PTS, &block) > 0);
        // Resume with a +2 frame gap relative to 8 retained invalid frames.
        assert!(input.push_pcm_frames(10, &block) > 0);
        // Contiguous after resumption: expected 14, observed 14.
        assert!(input.push_pcm_frames(14, &block) > 0);
        // Enter a second invalid run that stays active until close.
        assert!(input.push_pcm_frames(clock::INVALID_PTS, &block) > 0);
        input.finish(true);

        wait_wav(&master);
        assert_eq!(master.status(), MasterStatus::CheckTiming(20));
        assert_eq!(wav_pcm_bytes(dir.path()).len(), 20 * 6);

        let lines = parse_clock_log(&dir.path().join(clock::FILE_NAME), &[dir.path()]);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[1]["kind"], "invalid_pts");
        assert_eq!(lines[1]["wav_frame"], 0);
        assert_eq!(lines[1]["expected_pts"], 0);
        assert_eq!(lines[1]["block_frames"], 4);

        assert_eq!(lines[2]["kind"], "pts_resumed");
        assert_eq!(lines[2]["wav_frame"], 8);
        assert_eq!(lines[2]["invalid_start_wav_frame"], 0);
        assert_eq!(lines[2]["invalid_buffers"], 2);
        assert_eq!(lines[2]["invalid_frames"], 8);
        assert_eq!(lines[2]["expected_pts"], 8);
        assert_eq!(lines[2]["observed_pts"], 10);
        assert_eq!(lines[2]["delta_frames"], 2);
        assert_eq!(lines[2]["block_frames"], 4);

        assert_eq!(lines[3]["kind"], "invalid_pts");
        assert_eq!(lines[3]["wav_frame"], 16);
        assert_eq!(lines[3]["expected_pts"], 18);
        assert_eq!(lines[3]["block_frames"], 4);

        assert_eq!(lines[4]["kind"], "finish");
        assert_eq!(lines[4]["quality"], "check_timing");
        assert_eq!(lines[4]["total_frames"], 20);
        assert_eq!(lines[4]["actual_frames"], 20);
        assert_eq!(lines[4]["opening_pad_frames"], 0);
        assert_eq!(lines[4]["discontinuities"], 1);
        assert_eq!(lines[4]["gap_events"], 1);
        assert_eq!(lines[4]["gap_frames"], 2);
        assert_eq!(lines[4]["invalid_pts_runs"], 2);
        assert_eq!(lines[4]["invalid_pts_buffers"], 3);
        assert_eq!(lines[4]["invalid_pts_frames"], 12);
        assert_eq!(lines[4]["pts_resumptions"], 1);
        assert_eq!(lines[4]["ended_with_invalid_pts"], true);
        assert_eq!(lines[4]["events_logged"], 3);
        assert_eq!(lines[4]["events_dropped"], 0);
    }

    #[test]
    fn clock_log_open_failure_preserves_primary_and_backup_wav_and_never_silently_passes() {
        let dir = TempDir::new("open-fail");
        let backup = dir.path().join("backup");
        std::fs::create_dir(&backup).unwrap();
        let existing = dir.path().join(clock::FILE_NAME);
        std::fs::write(&existing, b"keep-existing\n").unwrap();

        let (mut mix, _processor) = ready_programme();
        let (master, mut input) = Master::open_for_test(
            dir.path(),
            true,
            Some(&backup),
            &mut mix,
            clock::SinkConfig::default(),
            clock::SinkConfig::default(),
            std::time::Duration::from_secs(2),
        )
        .unwrap();

        let block = [0.25f32, -0.25].repeat(32);
        assert!(input.push_pcm_frames(0, &block) > 0);
        assert!(input.push_pcm_frames(32, &block) > 0);
        input.finish(true);

        wait_wav(&master);
        assert_eq!(master.status(), MasterStatus::CheckTiming(64));
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep-existing\n");
        assert_eq!(wav_pcm_bytes(dir.path()).len(), 64 * 6);
        assert_eq!(wav_pcm_bytes(&backup), wav_pcm_bytes(dir.path()));
        assert!(master.progress.backup().unwrap().saved());

        let backup_lines = parse_clock_log(
            &backup.join(clock::FILE_NAME),
            &[dir.path(), backup.as_path()],
        );
        assert_eq!(backup_lines.len(), 2);
        assert_eq!(backup_lines[1]["quality"], "clean");
        assert_eq!(backup_lines[1]["total_frames"], 64);
    }

    #[test]
    fn deterministic_overrun_and_write_failure_preserve_wav_and_flag_check_timing() {
        // Part 1: deterministic bounded queue overrun while writer is stalled.
        let overrun_dir = TempDir::new("overrun");
        let (unblock_tx, unblock_rx) = std::sync::mpsc::channel();
        let (mut mix, _processor) = ready_programme();
        let (master, mut input) = Master::open_for_test(
            overrun_dir.path(),
            true,
            None,
            &mut mix,
            clock::SinkConfig {
                capacity: 4,
                fault: Some(clock::SinkFault::StallBeforeDrain(unblock_rx)),
            },
            clock::SinkConfig::default(),
            std::time::Duration::from_secs(2),
        )
        .unwrap();

        let frame = [0.5f32, -0.5];
        assert!(input.push_pcm_frames(0, &frame) > 0);
        // Push 10 distinct 1-sample discontinuities while the writer is blocked
        // before draining: 4 enter the bounded channel and 6 deterministically drop.
        let mut pts = 1i64;
        for _ in 0..10 {
            pts += 1;
            assert!(input.push_pcm_frames(pts, &frame) > 0);
            pts += 1;
        }
        // Finish must never block even when the bounded channel is completely full.
        let close_started = std::time::Instant::now();
        input.finish(true);
        assert!(close_started.elapsed() < std::time::Duration::from_millis(250));

        drop(unblock_tx);
        wait_wav(&master);
        assert_eq!(master.status(), MasterStatus::CheckTiming(11));
        assert_eq!(wav_pcm_bytes(overrun_dir.path()).len(), 11 * 6);

        let lines = parse_clock_log(
            &overrun_dir.path().join(clock::FILE_NAME),
            &[overrun_dir.path()],
        );
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[0]["kind"], "header");
        assert_eq!(lines[0]["queue_capacity"], 4);
        for incident in &lines[1..5] {
            assert_eq!(incident["kind"], "discontinuity");
            assert_eq!(incident["delta_frames"], 1);
        }
        assert_eq!(lines[5]["kind"], "finish");
        assert_eq!(lines[5]["quality"], "check_timing");
        assert_eq!(lines[5]["check_timing"], true);
        assert_eq!(lines[5]["total_frames"], 11);
        assert_eq!(lines[5]["discontinuities"], 10);
        assert_eq!(lines[5]["gap_frames"], 10);
        assert_eq!(lines[5]["events_logged"], 4);
        assert_eq!(lines[5]["events_dropped"], 6);
        assert_eq!(lines[5]["overflowed"], true);

        // Part 2: writer I/O failure on finish must never kill WAV or silently pass.
        let fail_dir = TempDir::new("write-fail");
        let (mut mix, _processor) = ready_programme();
        let (master, mut input) = Master::open_for_test(
            fail_dir.path(),
            true,
            None,
            &mut mix,
            clock::SinkConfig {
                capacity: 4,
                fault: Some(clock::SinkFault::FailAfterRecords(0)),
            },
            clock::SinkConfig::default(),
            std::time::Duration::from_secs(2),
        )
        .unwrap();

        assert!(input.push_pcm_frames(0, &frame) > 0);
        assert!(input.push_pcm_frames(1, &frame) > 0);
        input.finish(true);

        wait_wav(&master);
        assert_eq!(master.status(), MasterStatus::CheckTiming(2));
        assert_eq!(wav_pcm_bytes(fail_dir.path()).len(), 2 * 6);
    }

    #[test]
    fn a_missing_or_late_backup_report_warns_for_that_volume_only() {
        use std::time::Duration;
        for stall in [false, true] {
            let dir = TempDir::new("backup-report");
            let backup = dir.path().join("backup");
            std::fs::create_dir(&backup).unwrap();
            let (release, blocked) = std::sync::mpsc::channel();
            if !stall {
                std::fs::write(backup.join(clock::FILE_NAME), b"existing report").unwrap();
            }
            let (mut mix, _processor) = ready_programme();
            let (master, mut input) = Master::open_for_test(
                dir.path(),
                true,
                Some(&backup),
                &mut mix,
                clock::SinkConfig::default(),
                clock::SinkConfig {
                    capacity: 4,
                    fault: stall.then_some(clock::SinkFault::StallBeforeFinish(blocked)),
                },
                Duration::from_millis(500),
            )
            .unwrap();
            assert!(input.push_pcm_frames(0, &[0.25, -0.25]) > 0);
            input.finish(true);
            wait_wav(&master);
            assert_eq!(master.status(), MasterStatus::Saved(1));
            assert!(master.backup_clock_warning());
            assert!(master.progress.backup().unwrap().saved());
            assert_eq!(wav_pcm_bytes(&backup), wav_pcm_bytes(dir.path()));
            drop(release);
            if stall {
                master.clock.await_backup_for_test();
            }
            assert_eq!(master.poll_status(), MasterStatus::Saved(1));
            assert!(master.backup_clock_warning());
        }
    }

    #[test]
    fn slow_wav_drain_does_not_spend_the_clock_report_deadline() {
        use std::time::{Duration, Instant};
        let dir = TempDir::new("slow-wav");
        let (release, blocked) = std::sync::mpsc::channel();
        let (mut mix, _processor) = ready_programme();
        let (master, mut input) = Master::open_for_test(
            dir.path(),
            true,
            None,
            &mut mix,
            clock::SinkConfig {
                capacity: 4,
                fault: Some(clock::SinkFault::StallBeforeFinish(blocked)),
            },
            clock::SinkConfig::default(),
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(input.push_pcm_frames(0, &[0.25, -0.25]) > 0);
        // Keep the real WAV worker open for 2.5 s. Its report is clean
        // after 2.1 s, just beyond the report-only finalisation budget.
        let start = Instant::now();
        input.clock.finish(true);
        std::thread::sleep(Duration::from_millis(2100));
        assert_eq!(master.poll_status(), MasterStatus::Writing);
        drop(release);
        std::thread::sleep(Duration::from_millis(2500).saturating_sub(start.elapsed()));
        input.queue.close(true);
        if let Some(mut extras) = input.extras {
            extras.close(true);
        }
        wait_wav(&master);
        assert_eq!(master.status(), MasterStatus::Saved(1));
        assert_eq!(master.poll_status(), MasterStatus::Saved(1));
    }

    #[test]
    fn stalled_clock_finalisation_never_hangs_wav_close_or_master_status() {
        let dir = TempDir::new("stalled-finish");
        let (unblock_tx, unblock_rx) = std::sync::mpsc::channel();
        let (mut mix, _processor) = ready_programme();
        let (master, mut input) = Master::open_for_test(
            dir.path(),
            true,
            None,
            &mut mix,
            clock::SinkConfig {
                capacity: 4,
                fault: Some(clock::SinkFault::StallBeforeFinish(unblock_rx)),
            },
            clock::SinkConfig::default(),
            std::time::Duration::from_millis(60),
        )
        .unwrap();

        let block = [0.25f32, -0.25].repeat(16);
        assert!(input.push_pcm_frames(0, &block) > 0);
        assert!(input.push_pcm_frames(16, &block) > 0);

        let close_started = std::time::Instant::now();
        input.finish(true);
        assert!(close_started.elapsed() < std::time::Duration::from_millis(250));

        // WAV closes independently of the stalled clock writer.
        wait_wav(&master);
        assert_eq!(master.progress.frames(), 32);

        let poll_started = std::time::Instant::now();
        assert_eq!(master.poll_status(), MasterStatus::Writing);
        assert!(poll_started.elapsed() < std::time::Duration::from_millis(40));

        // The blocking final check still has a deadline.
        let wait_started = std::time::Instant::now();
        assert_eq!(master.status(), MasterStatus::CheckTiming(32));
        assert!(wait_started.elapsed() < std::time::Duration::from_secs(1));

        // Subsequent calls observe the latched timeout immediately without blocking again.
        let second_started = std::time::Instant::now();
        assert_eq!(master.status(), MasterStatus::CheckTiming(32));
        assert!(second_started.elapsed() < std::time::Duration::from_millis(40));

        // Unblock the background writer thread before removing the temporary directory.
        drop(unblock_tx);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let log_path = dir.path().join(clock::FILE_NAME);
        while std::fs::read_to_string(&log_path)
            .map(|s| s.lines().count())
            .unwrap_or(0)
            < 2
        {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
