use super::*;
use studio_audio::WavWriter;

const RATE: u32 = 8_000;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let base = std::env::temp_dir();
        let path = base.join(format!(
            "studio-wav-review-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn wav(
        &self,
        name: &str,
        channels: u16,
        frames: usize,
        muted: &[std::ops::Range<usize>],
    ) -> PathBuf {
        self.wav_at(name, RATE, channels, frames, muted)
    }

    fn wav_at(
        &self,
        name: &str,
        rate: u32,
        channels: u16,
        frames: usize,
        muted: &[std::ops::Range<usize>],
    ) -> PathBuf {
        let dir = self.0.join(name);
        fs::create_dir(&dir).unwrap();
        let mut writer = WavWriter::new(&dir, Format { rate, channels }).unwrap();
        let mut samples = Vec::new();
        for frame in 0..frames {
            let x = if muted.iter().any(|range| range.contains(&frame)) {
                0.
            } else {
                (frame % 10_000 + 1) as f32 / 30_000.
            };
            samples.push(x);
            if channels == 2 {
                samples.push(-x * 0.5);
            }
        }
        writer.write(&samples).unwrap();
        writer.finish().unwrap();
        dir.join("Audio-001.wav")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn selective_repair_across_read_blocks_is_exact_and_leaves_originals_and_other_passages_alone() {
    let dir = Scratch::new();
    let stopped = AtomicBool::default();
    let main = dir.wav_at("main", 48_000, 2, 80_000, &[25_000..38_000, 54_000..60_000]);
    let backup = dir.wav_at("backup", 48_000, 2, 80_000, &[]);
    let primary = fs::read(&main).unwrap();
    let intact = fs::read(&backup).unwrap();
    let mut review = Review::compare(&main, &backup, &stopped).unwrap();
    assert_eq!(review.changes.len(), 2);
    assert!(review.changes.iter().all(|c| !c.selected));
    assert!(review.save(&main, &backup, &dir.0, &stopped).is_err());
    review.changes[0].selected = true;
    let out = review.save(&main, &backup, &dir.0, &stopped).unwrap();
    let actual = fs::read(out.join("Repaired.wav")).unwrap();
    let mut expected = primary.clone();
    let range = HEADER + 25_000 * 6..HEADER + 38_000 * 6;
    expected[range.clone()].copy_from_slice(&intact[range]);
    assert_eq!(actual, expected);
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("Repair.json")).unwrap()).unwrap();
    assert_eq!(report["sha256"], format!("{:x}", Sha256::digest(&actual)));
    assert_eq!(report["differences"][0]["start_frame"], 25_000);
    assert_eq!(report["differences"][1]["use_backup"], false);
    review.changes[1].selected = true;
    let second = review.save(&main, &backup, &dir.0, &stopped).unwrap();
    assert_ne!(out, second);
    assert_eq!(fs::read(second.join("Repaired.wav")).unwrap(), intact);
    assert_eq!(fs::read(out.join("Repaired.wav")).unwrap(), expected);
    assert_eq!(fs::read(main).unwrap(), primary);
    assert_eq!(fs::read(backup).unwrap(), intact);
}

#[test]
fn missing_tail_requires_separate_consent_and_preserves_the_mono_pad() {
    let dir = Scratch::new();
    let stopped = AtomicBool::default();
    let missing = 4_000..6_000;
    let main = dir.wav("main", 1, 12_001, std::slice::from_ref(&missing));
    let backup = dir.wav("backup", 1, 87_003, &[]);
    let mut review = Review::compare(&main, &backup, &stopped).unwrap();
    assert_eq!(review.changes.len(), 2);
    assert_eq!(review.changes[1].start, 12_001);
    review.changes[0].selected = true;
    let first = review.save(&main, &backup, &dir.0, &stopped).unwrap();
    let short = dir.wav("expected", 1, 12_001, &[]);
    assert_eq!(
        fs::read(first.join("Repaired.wav")).unwrap(),
        fs::read(short).unwrap()
    );
    review.changes[1].selected = true;
    let second = review.save(&main, &backup, &dir.0, &stopped).unwrap();
    assert_eq!(
        fs::read(second.join("Repaired.wav")).unwrap(),
        fs::read(&backup).unwrap()
    );
    review.tail_end = BLOCK + 2;
    let trimmed = review.save(&main, &backup, &dir.0, &stopped).unwrap();
    let reference = dir.wav("trimmed", 1, BLOCK + 2, &[]);
    assert_eq!(
        fs::read(trimmed.join("Repaired.wav")).unwrap(),
        fs::read(reference).unwrap()
    );
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(trimmed.join("Repair.json")).unwrap()).unwrap();
    assert_eq!(report["differences"][1]["end_frame_exclusive"], 87_003);
    assert_eq!(
        report["differences"][1]["applied_end_frame_exclusive"],
        BLOCK + 2
    );
    review.tail_end = 87_004;
    assert!(review.save(&main, &backup, &dir.0, &stopped).is_err());
    assert!(Review::compare(&backup, &main, &stopped).is_err());
}

#[test]
fn require_matching_music_before_and_after_each_edit_and_limit_differences() {
    let dir = Scratch::new();
    let stop = AtomicBool::default();
    let intact = dir.wav("reference", 1, 160_000, &[]);
    let edge = dir.wav("edge", 1, 160_000, &[8_000..8_050, 159_999..160_000]);
    assert!(Review::compare(&edge, &intact, &stop).is_err());
    let silence = 9_000..12_000;
    let quiet = dir.wav("quiet", 1, 160_000, std::slice::from_ref(&silence));
    let damaged = dir.wav("damaged", 1, 160_000, &[8_000..9_000, 9_000..12_001]);
    assert!(Review::compare(&damaged, &quiet, &stop).is_err());
    let close = dir.wav("close", 1, 160_000, &[8_000..9_000, 9_001..9_100]);
    let review = Review::compare(&close, &intact, &stop).unwrap();
    assert_eq!(review.changes.len(), 1);
    assert_eq!(review.changes[0].end, 9_100);
    let many: Vec<_> = (1..=MAX_CHANGES + 1)
        .map(|i| i * 2_100..i * 2_100 + 1)
        .collect();
    let noisy = dir.wav("noisy", 1, 160_000, &many);
    assert!(Review::compare(&noisy, &intact, &stop).is_err());
}

#[test]
fn unrelated_stale_and_cancelled_work_never_produce_an_output() {
    let dir = Scratch::new();
    let stop = AtomicBool::default();
    let missing = 5_000..10_000;
    let main = dir.wav("main", 2, 24_000, std::slice::from_ref(&missing));
    let backup = dir.wav("backup", 2, 24_000, &[]);
    let mut review = Review::compare(&main, &backup, &stop).unwrap();
    review.changes[0].selected = true;
    stop.store(true, Ordering::Relaxed);
    assert!(Review::compare(&main, &backup, &stop).is_err());
    assert!(review.save(&main, &backup, &dir.0, &stop).is_err());
    stop.store(false, Ordering::Relaxed);
    let mut changed = fs::read(&backup).unwrap();
    changed[HEADER + 5001 * 6] ^= 1;
    fs::write(&backup, changed).unwrap();
    let err = review.save(&main, &backup, &dir.0, &stop).unwrap_err();
    assert_eq!(err.to_string(), MISMATCH);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
}

#[test]
fn reject_unmatched_signal_invalid_headers_stale_sizes_and_channel_changes() {
    let dir = Scratch::new();
    let stop = AtomicBool::default();
    let main = dir.wav("main", 1, 24_001, &[]);
    let identical = dir.wav("identical", 1, 24_001, &[]);
    assert!(
        Review::compare(&main, &identical, &stop)
            .unwrap()
            .changes
            .is_empty()
    );
    let stereo = dir.wav("stereo", 2, 24_001, &[]);
    assert!(Review::compare(&main, &stereo, &stop).is_err());
    let rate = dir.wav_at("rate", 44_100, 1, 24_001, &[]);
    assert!(Review::compare(&main, &rate, &stop).is_err());
    let mut bytes = fs::read(&identical).unwrap();
    bytes[HEADER..].fill(0);
    fs::write(&identical, &bytes).unwrap();
    assert!(Review::compare(&main, &identical, &stop).is_err());
    let longer_silence = dir.wav("silence", 1, 30_001, &[0..14_000, 14_000..30_001]);
    assert!(Review::compare(&identical, &longer_silence, &stop).is_err());
    for offset in [4, 20, 22, 24, 32, 44, 56, bytes.len() - 1] {
        bytes[offset] ^= 1;
        fs::write(&identical, &bytes).unwrap();
        assert!(Review::compare(&identical, &identical, &stop).is_err());
        bytes[offset] ^= 1;
    }
    fs::write(&identical, &bytes[..bytes.len() - 1]).unwrap();
    assert!(Review::compare(&main, &identical, &stop).is_err());
}
