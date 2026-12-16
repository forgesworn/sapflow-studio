use std::time::{Duration, Instant};
use studio_audio::{Session, Source, Status};

fn wait(s: &Session, ready: impl Fn(&Status) -> bool) -> Status {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = s.status();
        if ready(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline && !snapshot.done,
            "{:?}",
            snapshot.error
        );
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[test]
fn soundcheck_writes_nothing_until_armed_and_saves_before_done() {
    let mut audio = Session::check(Source::Tone);
    let s = wait(&audio, |s| s.format.is_some());
    assert_eq!((s.frames, s.directory), (0, None));
    assert!(s.peaks[0] > 0.24 && s.peaks[1] > 0.12);
    assert!(audio.cue("Check", "Test", None).is_err());
    audio.record(std::env::temp_dir()).unwrap();
    assert!(audio.record(std::env::temp_dir()).is_err());
    wait(&audio, |s| s.milliseconds() >= 110);
    audio.cue("Act one", "Main", Some(850)).unwrap();
    audio.stop().unwrap();
    assert!(audio.cue("Late", "Other", None).is_err());
    let end = wait(&audio, |s| s.done);
    assert_eq!(end.error, None);
    let dir = end.directory.unwrap();
    let wav = std::fs::read(dir.join("Audio-001.wav")).unwrap();
    let log = std::fs::read_to_string(dir.join("Cues.jsonl")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(wav.len(), 60 + end.frames as usize * 6);
    assert_eq!(log.lines().count(), 3);
    assert!(log.contains("Act one") && log.contains("stop") && !log.contains("Late"));
}

#[test]
fn invalid_destination_fails_without_claiming_recorded_frames() {
    let mut audio = Session::check(Source::Tone);
    wait(&audio, |s| s.format.is_some());
    audio.record(std::env::current_exe().unwrap()).unwrap();
    let end = wait(&audio, |s| s.done);
    assert!(end.error.is_some());
    assert!(end.directory.is_none());
    assert_eq!(end.frames, 0);
}

/// The companion script configures a synthetic stereo PCM. No fallback input.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "launch using scripts/check-alsa.sh"]
fn alsa_virtual_pair() {
    use std::io::Write;
    let fifo = std::env::var_os("STUDIO_AUDIO_PIPE").expect("Missing fixture");
    let input = studio_audio::devices().into_iter().find(|device| {
        matches!(device, Source::Device{id,..} if id == &cpal::DeviceId::new(cpal::HostId::Alsa,"studio_fixture"))
    }).expect("No ALSA fixture");
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let drop_right = Arc::new(AtomicBool::new(false));
    let mute = drop_right.clone();
    std::thread::spawn(move || {
        let mut pipe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(fifo)
            .unwrap();
        let block: Vec<_> = (0..480)
            .flat_map(|i| {
                let v = (i as f32 * std::f32::consts::TAU / 48.).sin();
                [0.5 * v, -0.25 * v].into_iter().flat_map(f32::to_le_bytes)
            })
            .collect();
        let mut left = block.clone();
        for frame in left.chunks_exact_mut(8) {
            frame[4..].fill(0);
        }
        loop {
            let generated = if mute.load(Ordering::Relaxed) {
                &left
            } else {
                &block
            };
            if pipe.write_all(generated).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let mut s = Session::check(input);
    let status = wait(&s, |s| s.format.is_some());
    println!("ALSA input {:?} peaks {:?}", status.format, status.peaks);
    assert!(status.peaks[0] > 0.48 && status.peaks[1] > 0.23);
    s.record(std::env::temp_dir()).unwrap();
    wait(&s, |s| s.milliseconds() >= 500);
    drop_right.store(true, Ordering::Relaxed);
    let loss = wait(&s, |s| s.alerts.latest.is_some());
    assert_eq!(
        loss.alerts.latest.unwrap().quiet,
        studio_audio::Quiet::Right
    );
    assert_eq!(loss.alerts.latest.unwrap().recovered_ms, None);
    drop_right.store(false, Ordering::Relaxed);
    wait(&s, |s| s.alerts.latest.unwrap().recovered_ms.is_some());
    s.stop().unwrap();
    let end = wait(&s, |s| s.done);
    assert_eq!(end.error, None);
    assert_eq!(end.alerts.report, studio_audio::Report::Saved);
    let dir = end.directory.unwrap();
    let wav = std::fs::read(dir.join("Audio-001.wav")).unwrap();
    let report = std::fs::read_to_string(dir.join("Audio checks.txt")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(report.ends_with("Right\n"));
    assert_eq!(wav.len(), 60 + 6 * end.frames as usize);
    assert!(
        wav[60..]
            .chunks_exact(6)
            .any(|s| s == [0, 0, 64, 0, 0, 224])
    );
    println!("Read back {} ALSA frames", end.frames);
}
