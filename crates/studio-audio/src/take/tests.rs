use super::*;

struct TestTake(Take);
impl TestTake {
    fn new(channels: u16) -> Self {
        Self(
            Take::create(
                &std::env::temp_dir(),
                Format {
                    rate: 48000,
                    channels,
                },
                true,
            )
            .unwrap(),
        )
    }
}
impl Drop for TestTake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0.wav.dir);
    }
}

fn read_size(bytes: &[u8]) -> usize {
    u32::from_le_bytes(bytes[56..60].try_into().unwrap()) as usize
}

#[test]
fn split_keeps_frames_channels_and_cue_origin() {
    let mut fixture = TestTake::new(2);
    let t = &mut fixture.0;
    t.wav.part_frames = 2;
    t.wav.write(&[-2., 2., 0., 0.5, -0.5, 0.25]).unwrap();
    t.cue("Song 1", "Stage", Some(700)).unwrap();
    t.finish(false).unwrap();
    let a = fs::read(t.wav.dir.join("Audio-001.wav")).unwrap();
    let b = fs::read(t.wav.dir.join("Audio-002.wav")).unwrap();
    assert_eq!((read_size(&a), read_size(&b)), (12, 6));
    assert_eq!(&a[60..], &[0, 0, 128, 255, 255, 127, 0, 0, 0, 0, 0, 64]);
    assert_eq!(&b[60..], &[0, 0, 192, 0, 0, 32]);
    let log: Vec<Value> = fs::read_to_string(t.wav.dir.join("Cues.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        log[1],
        json!({"event":"cue","title":"Song 1","scene":"Stage",
        "part":2,"frame":3,"part_frame":1,"obs_ms":700,"audio_ms":0})
    );
    assert_eq!(log[2]["event"], "stop");
}

#[test]
fn mono_padding_is_replaced_and_interruption_is_visible() {
    let mut f = TestTake::new(1);
    let t = &mut f.0;
    let path = t.wav.dir.join("Audio-001.wav");
    t.wav.write(&[0.25]).unwrap();
    t.cue("Intro", "Stage", None).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), 64);
    t.wav.write(&[0.5]).unwrap();
    t.finish(true).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[60..], &[0, 0, 32, 0, 0, 64]);
    assert!(
        fs::read_to_string(t.wav.dir.join("Cues.jsonl"))
            .unwrap()
            .contains("interrupted")
    );
}

#[test]
fn recover_new_copy_after_checkpoint_and_torn_final_frame() {
    let mut f = TestTake::new(2);
    let t = &mut f.0;
    let path = t.wav.dir.join("Audio-001.wav");
    t.wav.write(&vec![0.25; 96000]).unwrap();
    t.wav.write(&vec![0.5; 48000]).unwrap();
    t.wav.part.file.write_all(&[1, 2, 3, 4, 5]).unwrap();
    let old = fs::read(&path).unwrap();
    assert_eq!(read_size(&old), 288000);
    let copy = t.wav.dir.join("Saved.wav");
    assert_eq!(recover(&path, &copy).unwrap(), 1500);
    let new = fs::read(&copy).unwrap();
    assert_eq!(read_size(&new), 432000);
    assert_eq!(&new[60..], &old[60..old.len() - 5]);
    assert!(recover(&path, &copy).is_err());
    assert!(recover(&path, &path).is_err());
    assert_eq!(fs::read(&path).unwrap(), old);
    let unknown = t.wav.dir.join("Other.wav");
    fs::write(&unknown, [0; 128]).unwrap();
    let dst = t.wav.dir.join("Bad.wav");
    assert!(recover(&unknown, &dst).is_err());
    assert!(!dst.exists());
}

#[test]
fn collision_never_truncates_a_previous_part() {
    let mut f = TestTake::new(2);
    let t = &mut f.0;
    t.wav.part_frames = 1;
    let path = t.wav.dir.join("Audio-002.wav");
    fs::write(&path, b"existing audio").unwrap();
    assert!(t.wav.write(&[0.; 4]).is_err());
    assert_eq!(fs::read(path).unwrap(), b"existing audio");
    assert_eq!(
        read_size(&fs::read(t.wav.dir.join("Audio-001.wav")).unwrap()),
        6
    );
}

#[test]
fn audio_checks_follow_the_wav_across_parts_without_touching_cues_or_samples() {
    use crate::{Quiet, Report};
    let mut fixture = TestTake::new(2);
    let t = &mut fixture.0;
    t.wav.part_frames = 48000;
    let samples: Vec<f32> = [[0.3, 0.2], [0.3, 0.], [0.3, 0.], [0.3, 0.2]]
        .into_iter()
        .flat_map(|pair| pair.into_iter().cycle().take(48000))
        .collect();
    t.wav.write(&samples[..144000]).unwrap();
    assert_eq!(t.wav.alerts().latest.unwrap().quiet, Quiet::Right);
    t.cue("Song", "Stage", None).unwrap();
    let report = t.wav.dir.join("Audio checks.txt");
    assert!(!report.exists());
    t.wav.write(&samples[144000..]).unwrap();
    t.finish(false).unwrap();
    assert_eq!(t.wav.alerts().report, Report::Saved);
    assert!(
        fs::read_to_string(report)
            .unwrap()
            .contains("00:00:00.5\t00:00:01.5\tRight")
    );
    assert_eq!(
        fs::read_to_string(t.wav.dir.join("Cues.jsonl"))
            .unwrap()
            .lines()
            .count(),
        3
    );
    let mut pcm = Vec::new();
    pcm24(&samples, &mut pcm);
    for i in 0..2 {
        let actual = fs::read(t.wav.dir.join(format!("Audio-00{}.wav", i + 1))).unwrap();
        assert_eq!(&actual[60..], &pcm[i * 288000..(i + 1) * 288000]);
    }
}

#[test]
fn a_review_file_collision_preserves_the_recording_and_the_existing_file() {
    let mut fixture = TestTake::new(1);
    let t = &mut fixture.0;
    let path = t.wav.dir.join("Audio checks.txt");
    fs::write(&path, b"existing").unwrap();
    t.wav.write(&vec![0.3; 24000]).unwrap();
    t.wav.write(&vec![0.; 48000]).unwrap();
    t.finish(false).unwrap();
    assert_eq!(t.wav.alerts().report, crate::Report::Failed);
    assert_eq!(fs::read(path).unwrap(), b"existing");
    assert_eq!(
        read_size(&fs::read(t.wav.dir.join("Audio-001.wav")).unwrap()),
        216000
    );
}

#[test]
fn unfinished_loss_in_a_later_part_keeps_both_review_positions() {
    let mut fixture = TestTake::new(1);
    let t = &mut fixture.0;
    t.wav.part_frames = 48000;
    t.wav.write(&vec![0.25; 72000]).unwrap();
    t.wav.write(&vec![0.; 48000]).unwrap();
    t.finish(false).unwrap();
    let report = fs::read_to_string(t.wav.dir.join("Audio checks.txt")).unwrap();
    assert!(report.ends_with("002\t00:00:00.5\t00:00:01.5\tUnconfirmed\tMono\n"));
}

#[test]
fn unplayed_take_never_claims_recovery_or_creates_a_dropout_report() {
    let mut fixture = TestTake::new(2);
    let t = &mut fixture.0;
    t.wav.write(&vec![0.; 480000]).unwrap();
    t.finish(false).unwrap();
    assert!(t.wav.alerts().waiting);
    assert_eq!(t.wav.alerts().count, 0);
    assert!(!t.wav.dir.join("Audio checks.txt").exists());
}

#[test]
fn a_failed_cue_log_keeps_the_wav_and_a_failed_checkpoint_stops_it() {
    let mut fixture = TestTake::new(2);
    let take = &mut fixture.0;
    take.log = Some(File::open(take.wav.dir.join("Cues.jsonl")).unwrap());
    take.wav.write(&[0.25, -0.25]).unwrap();
    take.cue("First", "Test", None).unwrap();
    assert!(take.log_error);
    take.wav.write(&[0.5, -0.5]).unwrap();
    take.finish(false).unwrap();
    let path = take.wav.dir.join("Audio-001.wav");
    assert_eq!(read_size(&fs::read(&path).unwrap()), 12);
    take.wav.write(&[0.5, -0.5]).unwrap();
    take.wav.part.file = File::open(&path).unwrap();
    assert!(take.cue("Second", "Test", None).is_err());
    assert_eq!(read_size(&fs::read(&path).unwrap()), 12);
}

#[test]
fn torn_size_fields_and_partial_writes_prevent_all_retries_on_the_damaged_file() {
    for header in [false, true] {
        let mut fixture = TestTake::new(2);
        let wav = &mut fixture.0.wav;
        let path = wav.dir.join("Audio-001.wav");
        wav.write(&[0.25, -0.5]).unwrap();
        wav.inject(DiskFault::FullAfter(2));
        let error = if header {
            wav.checkpoint()
        } else {
            wav.write(&[-0.5, 0.25])
        };
        assert_eq!(error.unwrap_err().kind(), io::ErrorKind::StorageFull);
        let before = fs::read(&path).unwrap();
        assert!(wav.write(&[0.75, 0.75]).is_err());
        assert!(wav.checkpoint().is_err());
        assert!(wav.finish().is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        let copy = wav.dir.join("Copy.wav");
        recover(&path, &copy).unwrap();
        let bytes = fs::read(copy).unwrap();
        assert_eq!(read_size(&bytes), 6);
        assert_eq!(bytes[60..], [0, 0, 32, 0, 0, 192]);
    }
}
