//! Graceful OS shutdown signal handling (`SIGTERM`/`SIGINT` on Unix,
//! console control events on Windows) so an interrupted process checkpoints
//! and finalises active WAV, video parts, cues, and stream close before exit.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_unix_signal(_sig: i32) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

#[cfg(windows)]
unsafe extern "system" fn on_windows_ctrl(ctrl_type: u32) -> i32 {
    match ctrl_type {
        // CTRL_C_EVENT, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT
        0 | 1 | 2 | 5 | 6 => {
            SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
            1
        }
        _ => 0,
    }
}

/// Register async-signal-safe termination handlers once at startup.
pub fn install() {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
        }
        const SIGINT: i32 = 2;
        const SIGTERM: i32 = 15;
        // SAFETY: `on_unix_signal` performs only a single atomic boolean store.
        unsafe {
            let _ = signal(SIGINT, on_unix_signal);
            let _ = signal(SIGTERM, on_unix_signal);
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<unsafe extern "system" fn(u32) -> i32>,
                add: i32,
            ) -> i32;
        }
        // SAFETY: `on_windows_ctrl` performs only a single atomic boolean store.
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(on_windows_ctrl), 1);
        }
    }
}

pub fn requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::Acquire)
}

#[cfg_attr(not(all(test, unix)), allow(dead_code))]
pub(crate) fn finalise_video_session(
    session: &mut studio_video::Session,
    timeout: Duration,
) -> bool {
    session.stop();
    let deadline = Instant::now() + timeout;
    while !session.status().finished()
        || session
            .stream_status()
            .is_some_and(|status| !status.finished())
    {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    true
}

#[cfg_attr(not(all(test, unix)), allow(dead_code))]
pub(crate) fn finalise_audio_session(
    session: &mut studio_audio::Session,
    timeout: Duration,
) -> bool {
    let _ = session.stop();
    let deadline = Instant::now() + timeout;
    while !session.status().done {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    true
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf, process::Command};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let p =
                std::env::temp_dir().join(format!("studio-sigterm-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sigterm_finalises_audio_take_cleanly() {
        if let Some(dir_str) = std::env::var_os("STUDIO_SIGTERM_AUDIO_CHILD") {
            let dir = PathBuf::from(dir_str);
            install();
            let mut session = studio_audio::Session::check(studio_audio::Source::Tone);
            let ready_end = Instant::now() + Duration::from_secs(5);
            while session.status().format.is_none() {
                assert!(Instant::now() < ready_end);
                std::thread::sleep(Duration::from_millis(10));
            }
            session.record(dir.clone()).unwrap();
            loop {
                let st = session.status();
                assert_eq!(st.error, None);
                assert!(
                    !st.done,
                    "audio session ended unexpectedly before 4800 frames"
                );
                if st.frames >= 4800 {
                    break;
                }
                assert!(Instant::now() < ready_end);
                std::thread::sleep(Duration::from_millis(10));
            }
            session.cue("Before SIGTERM", "Desk", None).unwrap();
            fs::write(dir.join("ready"), b"ok").unwrap();
            let wait_end = Instant::now() + Duration::from_secs(10);
            while !requested() {
                assert!(Instant::now() < wait_end);
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(finalise_audio_session(&mut session, Duration::from_secs(6)));
            let st = session.status();
            assert_eq!(st.error, None);
            assert!(st.frames >= 4800);
            let take_dir = st.directory.unwrap();
            drop(session);
            fs::write(dir.join("take_path"), take_dir.to_string_lossy().as_bytes()).unwrap();
            std::process::exit(0);
        }

        let dir = TempDir::new("audio");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "shutdown::tests::sigterm_finalises_audio_take_cleanly",
            ])
            .env("STUDIO_SIGTERM_AUDIO_CHILD", &dir.0)
            .spawn()
            .unwrap();
        let sentinel = dir.0.join("ready");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !sentinel.exists() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(15));
        }
        let kill_status = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(kill_status.success());
        let status = child.wait().unwrap();
        assert!(status.success(), "child exited with {status:?}");

        let take_dir = PathBuf::from(fs::read_to_string(dir.0.join("take_path")).unwrap());
        let wav = fs::read(take_dir.join("Audio-001.wav")).unwrap();
        assert!(wav.len() > 60 + 4800 * 6);
        let declared_data = u32::from_le_bytes(wav[56..60].try_into().unwrap()) as usize;
        assert_eq!(wav.len(), 60 + declared_data);
        let cues = fs::read_to_string(take_dir.join("Cues.jsonl")).unwrap();
        assert!(cues.contains("Before SIGTERM"));
    }

    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "requires a hardware H.264 encoder on macOS"
    )]
    fn sigterm_finalises_video_and_rehearsal_cleanly() {
        use studio_video::{Input, MasterStatus, Session, Stream, StreamStatus};

        if let Some(dir_str) = std::env::var_os("STUDIO_SIGTERM_VIDEO_CHILD") {
            let dir = PathBuf::from(dir_str);
            install();
            let mut session = Session::open(Input::Pattern { tone: true }).unwrap();
            let ready_end = Instant::now() + Duration::from_secs(12);
            while session.status().preview == 0 || session.mix_status().mix.is_none() {
                assert!(Instant::now() < ready_end);
                std::thread::sleep(Duration::from_millis(12));
            }
            session
                .record_take(&dir, Some(Stream::Rehearsal), None)
                .unwrap();
            while session.status().milliseconds < 1200
                || session.status().frames == 0
                || !matches!(
                    session.stream_status(),
                    Some(StreamStatus::Receiving(n)) if n > 0
                )
            {
                assert!(Instant::now() < ready_end);
                std::thread::sleep(Duration::from_millis(12));
            }
            session.mark("Video SIGTERM cue").unwrap();
            fs::write(dir.join("ready"), b"ok").unwrap();
            let wait_end = Instant::now() + Duration::from_secs(10);
            while !requested() {
                assert!(Instant::now() < wait_end);
                std::thread::sleep(Duration::from_millis(12));
            }
            assert!(finalise_video_session(&mut session, Duration::from_secs(8)));
            assert_eq!(session.status().error(), None);
            assert!(matches!(
                session.master_status(),
                Some(MasterStatus::Saved(_))
            ));
            assert!(matches!(
                session.stream_status(),
                Some(StreamStatus::Saved(n)) if n > 0
            ));
            let folder = session.folder().unwrap().to_path_buf();
            drop(session);
            fs::write(dir.join("take_path"), folder.to_string_lossy().as_bytes()).unwrap();
            std::process::exit(0);
        }

        let dir = TempDir::new("video");
        let mut child_args = Vec::new();
        if cfg!(target_os = "macos") {
            child_args.push("--ignored");
        }
        child_args.extend([
            "--exact",
            "shutdown::tests::sigterm_finalises_video_and_rehearsal_cleanly",
        ]);
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(&child_args)
            .env("STUDIO_SIGTERM_VIDEO_CHILD", &dir.0)
            .spawn()
            .unwrap();
        let sentinel = dir.0.join("ready");
        let deadline = Instant::now() + Duration::from_secs(12);
        while !sentinel.exists() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(15));
        }
        let kill_status = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(kill_status.success());
        let status = child.wait().unwrap();
        assert!(status.success(), "child exited with {status:?}");

        let take_dir = PathBuf::from(fs::read_to_string(dir.0.join("take_path")).unwrap());
        let wav = fs::read(take_dir.join("Audio-001.wav")).unwrap();
        let declared_data = u32::from_le_bytes(wav[56..60].try_into().unwrap()) as usize;
        assert_eq!(wav.len(), 60 + declared_data);
        let stream_mp4 = fs::metadata(take_dir.join("Stream.mp4")).unwrap().len();
        assert!(stream_mp4 > 0);
        let video_name = if cfg!(target_os = "macos") {
            "Video-001.mp4"
        } else {
            "Video-001.mkv"
        };
        assert!(fs::metadata(take_dir.join(video_name)).unwrap().len() > 0);
        let cues = fs::read_to_string(take_dir.join("Cues.jsonl")).unwrap();
        assert!(cues.contains("Video SIGTERM cue"));
    }
}
