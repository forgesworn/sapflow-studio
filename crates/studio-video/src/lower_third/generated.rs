//! Exercise real encoders and decode both outputs. No camera or network.
use super::*;
use crate::{Input, MasterStatus, SceneCard, Session, Stream, StreamStatus};
use std::{fs, path::Path, process::Command, thread};

struct Local(std::path::PathBuf);
impl Drop for Local {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn wait(session: &Session, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(12);
    while !condition() {
        let status = session.status();
        assert!(
            status.error().is_none() && Instant::now() < deadline,
            "{status:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn verify_fade(path: &Path) {
    // The accent lies over an unchanging, dark part of the moving test pattern.
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-vf",
            "scale=1280:720,crop=4:20:150:624",
            "-pix_fmt",
            "gray",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let levels: Vec<u32> = output
        .stdout
        .chunks_exact(80)
        .map(|luma| luma.iter().map(|&n| u32::from(n)).sum::<u32>() / 80)
        .collect();
    eprintln!("{:?} title accent {levels:?}", path.file_name().unwrap());
    let start = levels.iter().position(|&v| v > 42).expect("title visible");
    let full = levels
        .iter()
        .position(|&v| v > 150)
        .expect("title fully lit");
    assert!(start >= 5 && (4..=6).contains(&(full - start)));
    assert!(
        levels[start..=full]
            .windows(2)
            .all(|pair| pair[1] > pair[0])
    );
    let hide = full
        + levels[full..]
            .iter()
            .position(|&v| v < 120)
            .expect("title hidden");
    assert!(
        hide >= full + 5 && levels[hide] < 42,
        "Hide must cut immediately"
    );
    let cut = hide
        + levels[hide..]
            .iter()
            .position(|&v| v > 42)
            .expect("second title");
    assert!(levels[cut] > 150, "The default title must cut immediately");
    assert!(
        levels.iter().rev().take(5).all(|&v| v < 42),
        "No stale title after a card"
    );
}

#[test]
#[ignore = "generated H.264 and independent FFmpeg readback on macOS"]
fn fade_reaches_movie_and_rehearsal_and_keeps_every_stereo_sample() {
    let path = std::env::temp_dir().join(format!("studio-title-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let local = Local(path);
    let mut session = Session::open(Input::Pattern { tone: true }).unwrap();
    wait(&session, || {
        session.status().preview > 0 && session.mix_status().mix.is_some()
    });
    let card = SceneCard::from_rgb(&vec![0; 1280 * 720 * 3]).unwrap();
    session
        .stream_and_record(&local.0, Stream::Rehearsal)
        .unwrap();
    let until = |ms| wait(&session, || session.status().milliseconds >= ms);
    until(600);
    let mut first = session
        .show_lower_third("Example Quartet", "First song", true)
        .unwrap();
    until(1300);
    assert_eq!(first.status(), TitleState::Applied);
    session.set_lower_third("", "").unwrap();
    wait(&session, || first.status() == TitleState::Ended);
    until(1900);
    let mut next = session
        .show_lower_third("Example Quartet", "Encore", false)
        .unwrap();
    until(2400);
    assert_eq!(next.status(), TitleState::Applied);
    session.cut_card(Some(&card)).unwrap();
    wait(&session, || next.status() == TitleState::Ended);
    until(2800);
    session.cut_card(None).unwrap();
    until(3400);
    session.stop();
    wait(&session, || session.status().finished());
    assert_eq!(session.status().error(), None);
    assert!(matches!(session.stream_status(), Some(StreamStatus::Saved(n)) if n > 0));
    let Some(MasterStatus::Saved(samples)) = session.master_status() else {
        panic!("Missing WAV")
    };
    assert_eq!(samples, session.status().frames as u64 * 1600);
    let dir = session.folder().unwrap();
    let wav = fs::read(dir.join("Audio-001.wav")).unwrap();
    assert_eq!(wav.len() as u64, 60 + samples * 6);
    // Both pilot tones and the flash pulse repeat every second, including
    // through the fade, hard cut and full-frame card. Compare even the tail.
    let pcm = &wav[60..];
    assert!(samples >= 3 * 48000 && pcm.iter().any(|&b| b != 0));
    assert!(
        pcm[48000 * 6..]
            .iter()
            .eq(pcm[..pcm.len() - 48000 * 6].iter())
    );
    eprintln!("{samples} stereo frames, exact repeating pilot tones");
    for file in ["Video-001.mp4", "Stream.mp4"] {
        verify_fade(&dir.join(file));
    }
}
