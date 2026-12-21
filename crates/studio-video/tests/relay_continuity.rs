#![cfg(target_os = "macos")]

use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use studio_video::{Input, MasterStatus, Session, Stream, StreamStatus, readback};

unsafe extern "C" {
    fn sf_relay_sync_vt_error_recovery_selftest() -> i32;
    fn sf_relay_aac_and_ownership_selftest() -> i32;
    fn sf_relay_video_timestamps_and_scaling_selftest() -> i32;
    fn sf_relay_hardware_generated_path_selftest() -> i32;
}

struct TempDir(PathBuf);

impl TempDir {
    fn create(prefix: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).expect("create temporary test directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wait_for(session: &Session, ready: impl Fn(&Session) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(14);
    while !ready(session) {
        let s = session.status();
        assert!(
            s.error().is_none() && Instant::now() < deadline,
            "unexpected session state while waiting: {s:?}"
        );
        thread::sleep(Duration::from_millis(12));
    }
}

#[test]
fn sync_vt_errors_and_dropped_callbacks_never_wedge_relay_video() {
    // SAFETY: self-contained native fixture using synthetic in-memory buffers only.
    let code = unsafe { sf_relay_sync_vt_error_recovery_selftest() };
    assert_eq!(
        code, 0,
        "sf_relay_sync_vt_error_recovery_selftest failed at check {code}"
    );
}

#[test]
fn relay_aac_priming_discontinuity_and_ownership_cleanup() {
    // SAFETY: self-contained native fixture exercising real CoreAudio AAC on SFPulse PCM.
    let code = unsafe { sf_relay_aac_and_ownership_selftest() };
    assert_eq!(
        code, 0,
        "sf_relay_aac_and_ownership_selftest failed at check {code}"
    );
}

#[test]
fn relay_video_timestamps_and_adaptive_scaling() {
    // SAFETY: self-contained native fixture using synthetic H.264 samples and SFPattern buffers.
    let code = unsafe { sf_relay_video_timestamps_and_scaling_selftest() };
    assert_eq!(
        code, 0,
        "sf_relay_video_timestamps_and_scaling_selftest failed at check {code}"
    );
}

#[test]
#[ignore = "requires a hardware H.264 encoder on macOS"]
fn relay_recovers_on_real_hardware_vt_and_generated_media_after_ten_sync_errors() {
    // SAFETY: self-contained native fixture driving real SFEncoder, SFPattern, SFPulse and AAC.
    let code = unsafe { sf_relay_hardware_generated_path_selftest() };
    assert_eq!(
        code, 0,
        "sf_relay_hardware_generated_path_selftest failed at check {code}"
    );
}

#[test]
#[ignore = "requires a hardware H.264 encoder on macOS"]
fn generated_pattern_rehearsal_produces_synced_aac_and_h264() {
    let temp = TempDir::create("studio-relay-rehearsal");
    let mut session = Session::open(Input::Pattern { tone: true }).expect("open pattern session");
    wait_for(&session, |s| {
        s.status().preview > 0 && s.mix_status().mix.is_some()
    });
    session
        .stream_and_record(&temp.0, Stream::Rehearsal)
        .expect("start generated rehearsal");
    wait_for(&session, |s| s.status().milliseconds >= 3000);
    session.stop();
    wait_for(&session, |s| s.status().finished());

    let final_status = session.status();
    assert_eq!(final_status.error(), None);
    assert!(final_status.hardware());
    assert!(final_status.has_audio());
    assert!(
        matches!(session.stream_status(), Some(StreamStatus::Saved(n)) if n > 0),
        "unexpected stream status: {:?}",
        session.stream_status()
    );
    assert!(
        matches!(session.master_status(), Some(MasterStatus::Saved(frames)) if frames >= 144_000),
        "unexpected master status: {:?}",
        session.master_status()
    );
    let stream_path = session.folder().expect("take folder").join("Stream.mp4");
    let playback = readback(&stream_path, true).expect("read back rehearsal Stream.mp4");
    assert!(playback.rgba.iter().any(|&b| b != 0));
    assert!(
        playback.peak.is_some_and(|peak| peak > 4000),
        "unexpected audio peak: {:?}",
        playback.peak
    );
}
