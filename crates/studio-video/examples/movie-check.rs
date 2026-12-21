#[cfg(not(target_os = "macos"))]
fn local_movies() -> Result<(), &'static str> {
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };
    use studio_video::{Input, MasterStatus, PREVIEW_BYTES, Session};
    let parent = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("Choose a scratch directory")?,
    );
    for tone in [true, false] {
        let mut session = Session::open(Input::Pattern { tone })?;
        let mut pixels = vec![0; PREVIEW_BYTES];
        let mut after = 0;
        let end = Instant::now() + Duration::from_secs(20);
        let mut cue = None;
        loop {
            let status = session.preview(&mut pixels, after);
            after = status.preview;
            assert!(Instant::now() < end, "{status:?}");
            if let Some(e) = status.error() {
                return Err(e);
            }
            if status.finished() {
                assert!(cue.is_some() && status.frames > 24);
                if tone {
                    let Some(MasterStatus::Saved(n)) = session.master_status() else {
                        panic!("No WAV")
                    };
                    assert_eq!(n / 48, status.milliseconds as u64);
                } else {
                    assert_eq!(session.master_status(), None)
                }
                println!(
                    "{} ms, {} pictures, {} dropped, {} bytes in {}",
                    status.milliseconds,
                    status.frames,
                    status.dropped,
                    status.video_bytes,
                    session.folder().unwrap().display()
                );
                break;
            }
            if status.ready() && session.folder().is_none() {
                assert_eq!(status.has_audio(), tone);
                assert!(pixels.iter().any(|&p| p != 0));
                session.record(&parent)?;
                assert!(session.record(&parent).is_err());
            }
            if status.milliseconds >= 550 && cue.is_none() {
                cue = Some(session.mark("Opening act")?)
            }
            if status.milliseconds >= if tone { 3400 } else { 1250 } {
                session.stop();
                assert!(session.mark("Too late").is_err());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn gig_complete(state: &studio_video::Status, seconds: i64) -> bool {
    // Reset at Record and advanced synchronously for each stereo block.
    // Writer acknowledgements can lag and a holding picture can replace
    // an omitted input on the very same tick.
    state.soundcheck.frames >= seconds as u64 * 48_000
}

#[cfg(target_os = "macos")]
fn expected_audio_buffers(state: &studio_video::Status, gig: bool) -> i64 {
    let replacements = if gig { state.holding_frames } else { 0 };
    let unfilled = state
        .movie_skipped
        .checked_sub(replacements)
        .expect("More holding pictures than omitted inputs");
    state.frames + unfilled as i64
}

#[cfg(all(target_os = "macos", feature = "audit-encoder"))]
#[derive(Default)]
struct MonitorEvidence {
    result: Option<Result<studio_audio::headphones::MonitorReport, &'static str>>,
}

#[cfg(all(target_os = "macos", feature = "audit-encoder"))]
impl MonitorEvidence {
    // Record the immediate outcome even if a later, independent check fails.
    // Never return an error to the stop path while the drives are draining.
    fn record(&mut self, result: Result<studio_audio::headphones::MonitorReport, &'static str>) {
        match &result {
            Ok(report) => println!("Silent monitor {report:?}"),
            Err(reason) => println!("Silent monitor failed: {reason} Checking the recordings."),
        }
        self.result = Some(result);
    }

    fn verify(self, requested: u64, saved: u64) -> Result<(), &'static str> {
        let report = self.result.ok_or("No silent monitor evidence")??;
        assert!(
            report.verified(requested, saved),
            "Silent monitor failed verification: {report:?}"
        );
        Ok(())
    }
}

fn main() -> Result<(), &'static str> {
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };
    use studio_video::{
        Endpoint, Input, LocalServer, MasterStatus, PREVIEW_BYTES, Session, Stream, StreamStatus,
    };
    let dest = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("Select an empty test directory")?,
    );
    if dest == std::path::Path::new("--devices") {
        let devices = studio_video::devices();
        println!(
            "Inputs found: {} camera(s), {} sound input(s)",
            devices.iter().filter(|d| !d.audio).count(),
            devices.iter().filter(|d| d.audio).count()
        );
        return Ok(());
    }
    #[cfg(not(target_os = "macos"))]
    if std::env::args_os().len() == 2 {
        return local_movies();
    }
    #[cfg(target_os = "macos")]
    if dest == std::path::Path::new("--recover") {
        let source = PathBuf::from(std::env::args_os().nth(2).ok_or("Missing source")?);
        let output = PathBuf::from(std::env::args_os().nth(3).ok_or("Missing destination")?);
        let ms = studio_video::recover(&source, &output)?;
        println!("Recovered {ms} ms");
        assert!(studio_video::recover(&source, &output).is_err());
        return Ok(());
    }
    let interrupt = std::env::args().nth(2).as_deref() == Some("--interrupt");
    let args: Vec<_> = std::env::args().skip(2).collect();
    let flag = |f: &str| args.iter().any(|v| v == f);
    let tone = !flag("--silent");
    let local = flag("--local");
    let secure = flag("--secure");
    let mut min_video = 4_000_000;
    let rehearsal = flag("--rehearse");
    let fail = flag("--expect-failure");
    let gig = flag("--gig");
    if gig && (!secure || !tone || interrupt || rehearsal || local) {
        return Err("Use --gig --secure with the loopback receiver and test tones.");
    }
    let viewer_loss = flag("--viewer-loss");
    if viewer_loss
        && (!local
            || secure
            || rehearsal
            || interrupt
            || std::env::var_os("STUDIO_TEST_LOSS").is_none())
    {
        return Err("Use --viewer-loss with the local stereo loss fixture.");
    }
    let mut quiet_channels = Vec::new();
    let listener = if gig || viewer_loss {
        let port: u16 = std::env::var("STUDIO_VIEWER_PORT")
            .unwrap()
            .parse()
            .unwrap();
        let url = format!("http://127.0.0.1:{port}/live/event-studio/index.m3u8");
        Some(studio_video::Viewer::parse(&url)?.start()?)
    } else {
        None
    };
    let mut heard = [false; 3];
    let mut stale = false;
    let mut previous_sound = None;
    let mut last_state = None;
    let mut restored = false;
    let mut sending_since = None;
    let mut requested = None;
    let mut waiting_restore = false;
    let mut radio_since = None;
    // Extended runs only reach generated local and loopback fixtures.
    let duration = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--seconds="))
        .map(|value| {
            value
                .parse::<i64>()
                .ok()
                .filter(|s| {
                    (6..=43200).contains(s)
                        && (!local || viewer_loss)
                        && (!secure || gig)
                        && !interrupt
                })
                .ok_or(
                    "Choose 6 to 43200 seconds for a local recording, rehearsal or loopback gig.",
                )
        })
        .transpose()?;
    let losses = std::env::var_os("STUDIO_TEST_LOSS").is_some();
    #[cfg(target_os = "macos")]
    let camera_loss = std::env::var("STUDIO_TEST_CAMERA_LOSS").as_deref() == Ok("1");
    if losses && (!tone || duration.is_none_or(|n| n < 12)) {
        return Err("Use --seconds=12 with the generated stereo loss fixture.");
    }
    let drive = std::env::var("STUDIO_TEST_DRIVE").ok();
    let second = std::env::var("STUDIO_TEST_BACKUP").ok();
    let backup = std::env::var_os("STUDIO_CHECK_BACKUP")
        .map(|p| studio_audio::BackupFolder::select(p.into()))
        .transpose()?;
    let desk = flag("--desk-check");
    if desk
        && !(cfg!(all(target_os = "macos", feature = "audit-encoder"))
            && gig
            && flag("--stems")
            && backup.is_some()
            && duration.is_some_and(|s| (75..=7200).contains(&s)))
    {
        return Err("Use an audit build with --secure --gig --stems and a private backup volume.");
    }
    if let Some(folder) = &backup {
        let loopback =
            local && flag("--long") && !secure && !rehearsal && drive.as_deref() == Some("low");
        if !tone
            || !(desk || loopback || rehearsal && duration.is_some_and(|s| (9..=30).contains(&s)))
        {
            return Err("Use --rehearse --seconds=10 for a generated backup check.");
        }
        if flag("--audio-check") {
            return audio_check(&dest, folder);
        }
    }
    let mut second_backlog = 0;
    let drive_seconds = if local && flag("--long") {
        Some(12)
    } else {
        duration
    };
    if let Some(mode) = drive.as_deref()
        && (!matches!(mode, "low" | "slow" | "movie" | "failed")
            || losses
            || !tone
            || drive_seconds.is_none_or(|s| s < 9))
    {
        return Err("Use a generated drive fixture with --seconds=10.");
    }
    let mut backlog = 0;
    let mut later_cue = false;
    let mut previous_alerts = studio_audio::Alerts::default();
    let mut transitions = vec![];
    let mut receiving = false;
    let mut stopped = false;
    let mut retrying = false;
    let mut session = Session::open(Input::Pattern { tone })?;
    let mut pixels = vec![0u8; PREVIEW_BYTES];
    let mut previous = 0;
    let mut marked = false;
    #[cfg(target_os = "macos")]
    let mut mix_selected = false;
    #[cfg(target_os = "macos")]
    let mut title_state = 0;
    #[cfg(all(target_os = "macos", feature = "audit-encoder"))]
    let mut monitor_result = MonitorEvidence::default();
    let card = if desk {
        Some(studio_video::SceneCard::from_rgb(&vec![
            240;
            1280 * 720 * 3
        ])?)
    } else {
        None
    };
    let mut cuts = 0;
    #[cfg(all(target_os = "macos", feature = "audit-encoder"))]
    let mut monitoring: Option<studio_audio::headphones::MonitorAudit> = None;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(28 + duration.unwrap_or(0) as u64) {
        std::thread::sleep(Duration::from_millis(15));
        let state = session.preview(&mut pixels, previous);
        #[cfg(target_os = "macos")]
        if state.active() && std::env::var_os("STUDIO_TEST_TITLE").is_some() {
            if title_state == 0 && state.milliseconds >= 3600 {
                session.set_lower_third("The Example Trio", "Song two")?;
                title_state = 1;
            } else if title_state == 1 && state.milliseconds >= 7000 {
                session.set_lower_third("", "")?;
                title_state = 2;
            }
        }
        if desk && state.active() {
            if cuts == 0 && state.milliseconds >= 24000 {
                session.cut_card(card.as_ref())?;
                cuts = 1;
            } else if cuts == 1 && state.milliseconds >= 26500 {
                session.cut_card(None)?;
                cuts = 2;
            }
        }
        let alerts = session.alerts();
        backlog = backlog.max(session.drive().pending_ms);
        if let Some(b) = session.backup() {
            second_backlog = second_backlog.max(b.drive.pending_ms);
        }
        if state.finished() && backup.is_some() {
            let b = session.backup().unwrap();
            assert!(b.result.is_some());
            assert!(!session.cue_error() && marked && later_cue);
            let main = session.folder().unwrap();
            let primary_failed = drive.as_deref() == Some("failed");
            let secondary_failed = second.as_deref() == Some("failed");
            assert_eq!(b.failed(), secondary_failed);
            assert_eq!(b.saved(), !secondary_failed);
            assert_eq!(
                matches!(session.master_status(), Some(MasterStatus::Failed(_))),
                primary_failed
            );
            assert!(second.as_deref() != Some("slow") || second_backlog >= 5000);
            assert!(second.as_deref() != Some("low") || b.drive.low_seconds.is_some());
            compare(
                main,
                &b.directory,
                session.wav_frames(),
                primary_failed,
                secondary_failed,
            );
            println!(
                "Backup {:?}, primary {:?}, {} frames, peak backup queue {} ms, matched PCM and cues",
                b.result,
                session.master_status(),
                session.wav_frames(),
                second_backlog
            );
            assert!(session.wav_frames() >= drive_seconds.unwrap() as u64 * 48000);
            assert!(session.wav_frames().abs_diff(state.soundcheck.frames) < 1601);
            if desk {
                assert_eq!(cuts, 2);
                #[cfg(target_os = "macos")]
                assert_eq!(title_state, 2);
            }
            if local || desk {
                assert_eq!(session.stream_status(), Some(StreamStatus::Sent));
            } else {
                assert!(matches!(session.stream_status(),Some(StreamStatus::Saved(n)) if n>0));
            }
        }
        if alerts.latest != previous_alerts.latest {
            let change = alerts.latest.unwrap();
            println!(
                "WAV warning at {} ms: {change:?}",
                session.wav_frames() / 48
            );
            transitions.push((change.quiet, change.start_ms, change.recovered_ms));
            previous_alerts = alerts;
        }
        if gig || viewer_loss {
            let current = session.stream_status();
            let sound = listener.as_ref().unwrap().state();
            if sound == studio_video::ListenState::Stalled {
                stale = true;
            }
            if previous_sound != Some(sound) {
                use studio_video::ListenState::*;
                if viewer_loss
                    && matches!(sound, RightQuiet | Quiet | LeftQuiet)
                    && quiet_channels.last().map(|&(channel, _)| channel) != Some(sound)
                {
                    quiet_channels.push((sound, state.milliseconds));
                }
                println!("{} ms · Viewer {sound:?}", state.milliseconds);
                previous_sound = Some(sound);
            }
            if current != Some(StreamStatus::Sending) {
                sending_since = None;
            }
            if sound == studio_video::ListenState::Stereo {
                match current {
                    Some(StreamStatus::Sending) if !restored => heard[0] = true,
                    Some(StreamStatus::AudioOnly)
                        if radio_since
                            .is_some_and(|s: Instant| s.elapsed() > Duration::from_secs(6)) =>
                    {
                        heard[1] = true
                    }
                    // Wait past the viewer’s stale threshold so an old
                    // sample cannot pass the post-restore check.
                    Some(StreamStatus::Sending)
                        if sending_since.get_or_insert_with(Instant::now).elapsed()
                            > Duration::from_secs(6) =>
                    {
                        heard[2] = true
                    }
                    _ => (),
                }
            }
            if current != last_state {
                println!(
                    "{} ms · {current:?} · {} recoveries · {} WAV frames",
                    state.milliseconds,
                    session.stream_recoveries(),
                    session.wav_frames()
                );
                last_state = current;
            }
            // If a slow new handshake fell back to sound again, the old
            // request has been consumed. Start a fresh observation window.
            if current == Some(StreamStatus::Sending)
                || requested.is_some_and(|n| session.stream_recoveries() != n)
            {
                requested = None;
                radio_since = None;
            }
            if current == Some(StreamStatus::AudioOnly)
                && requested.is_none()
                && radio_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(9)
            {
                // Honour the same recorder roll budget as the live desk.
                // A refused click must never count as a restoration.
                let wait = session.restore_wait();
                if wait.is_zero() {
                    requested = Some(session.stream_recoveries());
                    session.restore_video();
                    restored = true;
                    heard[2] = false;
                    radio_since = None;
                    waiting_restore = false;
                    println!("{} ms · Requested picture restoration", state.milliseconds);
                } else if !waiting_restore {
                    eprintln!(
                        "{} ms · Waiting {wait:?} to restore picture",
                        state.milliseconds
                    );
                    waiting_restore = true;
                }
            }
        }
        if matches!(
            session.stream_status(),
            Some(StreamStatus::Receiving(_) | StreamStatus::Sending)
        ) {
            receiving = true;
        }
        retrying |= matches!(
            session.stream_status(),
            Some(StreamStatus::Reconnecting { .. })
        );
        // A failed primary still fails the final Sent assertion. Give the
        // independent master and backup their complete scheduled run first.
        if !gig
            && !fail
            && let Some(StreamStatus::Failed(reason)) = session.stream_status()
        {
            return Err(reason);
        }
        if let Some(rate) = session.video_target() {
            min_video = min_video.min(rate);
        }
        if state.finished()
            && let Some(mode) = drive.as_deref()
        {
            assert!(later_cue && marked && state.frames > 0);
            let failed = mode == "failed";
            assert_eq!(state.movie_error().is_none(), failed);
            assert_eq!(state.error(), state.movie_error());
            if failed {
                assert!(matches!(
                    session.master_status(),
                    Some(MasterStatus::Failed(_))
                ));
            } else {
                assert_eq!(
                    session.master_status(),
                    Some(MasterStatus::Saved(session.wav_frames()))
                );
                assert!(session.wav_frames() >= drive_seconds.unwrap() as u64 * 48000);
                assert!(session.wav_frames().abs_diff(state.soundcheck.frames) < 1601);
            }
            assert!(mode != "slow" || backlog >= 5000);
            assert!(mode != "low" || session.drive().low_seconds.is_some());
            if rehearsal {
                assert!(matches!(session.stream_status(), Some(StreamStatus::Saved(n)) if n > 0));
            } else if local {
                assert_eq!(session.stream_status(), Some(StreamStatus::Sent));
            }
            println!(
                "{mode} · {backlog} ms peak backlog · {} pictures · {} ms · {} WAV frames · {:?} · {:?} · {:?}",
                state.frames,
                state.milliseconds,
                session.wav_frames(),
                state.movie_error(),
                session.master_status(),
                session.stream_status()
            );
        } else if state.finished() {
            #[cfg(not(target_os = "macos"))]
            if tone {
                let Some(MasterStatus::Saved(n)) = session.master_status() else {
                    panic!("No WAV")
                };
                assert_eq!(n / 48, state.milliseconds as u64);
            } else {
                assert_eq!(session.master_status(), None);
            }
            #[cfg(target_os = "macos")]
            if camera_loss {
                assert_eq!(state.camera_losses, 1, "{state:?}");
                assert!(!state.camera_absent() && state.holding_frames > 0);
                assert!(state.audio_buffers >= 360, "{state:?}");
                assert_eq!(
                    session.master_status(),
                    Some(MasterStatus::Saved(state.audio_buffers as u64 * 1600))
                );
                println!(
                    "Camera recovered · {} holding pictures · {} WAV frames",
                    state.holding_frames,
                    session.wav_frames()
                );
            } else {
                assert_eq!(
                    session.master_status(),
                    tone.then(|| {
                        let frames = state.audio_buffers as u64 * 1600;
                        if gig {
                            assert_eq!(state.soundcheck.frames, frames, "{state:?}");
                        }
                        if std::env::var_os("STUDIO_TEST_CLOCK_FAULT").is_some() {
                            MasterStatus::CheckTiming(frames)
                        } else {
                            MasterStatus::Saved(frames)
                        }
                    })
                );
            }
            #[cfg(target_os = "macos")]
            if flag("--stems") {
                let status = session.mix_status();
                assert_eq!(status.tracks.saved, 2);
                assert!(!status.tracks.report_failed);
                assert_eq!(status.preroll_saved, Some(true));
                let dir = session.folder().unwrap();
                for channel in [1, 2] {
                    let mut frames = 0;
                    for part in
                        std::fs::read_dir(dir.join(format!("Dry channel {channel:02}"))).unwrap()
                    {
                        let file = part.unwrap();
                        if file.path().extension().and_then(|s| s.to_str()) == Some("wav") {
                            let bytes = file.metadata().unwrap().len() - 60;
                            assert_eq!(bytes % 3, 0);
                            frames += bytes / 3;
                        }
                    }
                    assert_eq!(frames, session.wav_frames());
                }
                println!(
                    "Dry channels match {} master frames, {} private preview frames",
                    session.wav_frames(),
                    status.preroll_frames
                );
            }
            assert_eq!(state.clips, 0);
            if losses {
                use studio_audio::Quiet::*;
                assert_eq!(alerts.report, studio_audio::Report::Saved);
                assert_eq!(alerts.count, 3);
                assert_eq!(
                    transitions,
                    [
                        (Right, 1000, None),
                        (Right, 1000, Some(3000)),
                        (Both, 4000, None),
                        (Both, 4000, Some(6000)),
                        (Left, 7000, None),
                        (Left, 7000, Some(9000)),
                    ]
                );
            } else {
                assert_eq!(alerts, studio_audio::Alerts::default());
            }
            if tone {
                assert!(state.peak > 400 && state.peak_right > 400);
            }
            if flag("--pressure") {
                println!(
                    "Lowest stream video target {min_video} bps, final target {:?}",
                    session.video_target()
                );
                assert!(min_video < 4_000_000);
                assert!(session.video_target().unwrap() > min_video);
            }
            println!("Primary delivery {:?}", session.stream_delivery());
            let result = session.stream_status();
            println!("Stream result {result:?} (in progress before stop: {receiving})");
            if flag("--expect-retry") {
                assert!(receiving && retrying && result == Some(StreamStatus::Stopped));
            } else if fail {
                assert!(!retrying && matches!(result, Some(StreamStatus::Failed(_))));
            } else if flag("--stop-stream") {
                assert!(receiving && stopped && result == Some(StreamStatus::Stopped));
            } else if rehearsal {
                assert!(receiving && matches!(result,Some(StreamStatus::Saved(n)) if n>=3));
                #[cfg(target_os = "macos")]
                {
                    let checked = studio_video::readback(
                        &session.folder().unwrap().join("Stream.mp4"),
                        tone,
                    )?;
                    if std::env::var("STUDIO_TEST_OPENING_LOSS").as_deref() != Ok("1") {
                        assert!(checked.rgba[0] > 190 && checked.rgba[2] > 190);
                    }
                    assert_eq!(checked.peak.is_some(), tone);
                    assert!(checked.peak.is_none_or(|peak| peak > 4000));
                    println!(
                        "Received picture decoded, opening audio peak {:?}",
                        checked.peak
                    );
                }
            } else if local || secure {
                assert!(receiving && result == Some(StreamStatus::Sent));
                if viewer_loss {
                    use studio_video::ListenState::*;
                    // Both generators also mute both channels at 10–10.5 s.
                    // The WAV alarm needs a full second, but a viewer poll
                    // can land on that short pause in the latest HLS part.
                    assert!(
                        matches!(
                            quiet_channels.as_slice(),
                            [(RightQuiet, _), (Quiet, _), (LeftQuiet, _)]
                                | [
                                    (RightQuiet, _),
                                    (Quiet, _),
                                    (LeftQuiet, _),
                                    (Quiet, 10_000..=11_000)
                                ]
                        ),
                        "Unexpected audience losses: {quiet_channels:?}"
                    );
                    assert_eq!(previous_sound, Some(Stereo));
                }
                if gig {
                    println!("Viewer stereo before, during and after audio-only {heard:?}");
                    assert!(stale || std::env::var_os("STUDIO_TEST_OUTAGE").is_none());
                    assert!(
                        restored && session.stream_recoveries() >= 3 && heard == [true; 3],
                        "restored={restored}, stereo before/during/after={heard:?}, last={last_state:?}"
                    );
                }
            } else {
                assert!(result.is_none());
            }
            if let Some(e) = state.error() {
                eprintln!("{state:?}");
                return Err(e);
            }
            #[cfg(not(target_os = "macos"))]
            {
                assert!(
                    marked && state.frames > 30 && state.has_audio() == tone,
                    "{state:?}"
                );
                println!(
                    "Local MKV {} ms, {} pictures, {} dropped, {} stream pictures skipped",
                    state.milliseconds, state.frames, state.dropped, state.stream_skipped
                );
            }
            #[cfg(target_os = "macos")]
            if !state.hardware()
                || !marked
                || state.dropped != 0
                || state.has_audio() != tone
                || !camera_loss
                    && state.audio_buffers
                        != if tone {
                            expected_audio_buffers(&state, gig)
                        } else {
                            0
                        }
                || state.frames < 160
            {
                eprintln!("{state:?}");
                return Err("Incomplete hardware/recording check");
            }
            #[cfg(target_os = "macos")]
            {
                let skipped = if std::env::var_os("STUDIO_TEST_ENCODER").is_some() {
                    6
                } else {
                    0
                };
                if gig {
                    assert!(state.movie_skipped >= skipped && state.stream_skipped >= skipped);
                    if std::env::var_os("STUDIO_TEST_RELAY_FAULT").is_some() {
                        assert!(state.stream_skipped >= skipped + 60);
                        assert!(session.stream_recoveries() >= 6);
                    }
                } else {
                    assert_eq!(state.movie_skipped, skipped);
                    assert_eq!(
                        state.stream_skipped,
                        if local || secure || rehearsal {
                            skipped
                        } else {
                            0
                        }
                    );
                }
                println!("Hardware H.264 confirmed, {state:?}");
            }
        }
        if state.finished() {
            // A monitor failure must still fail the rehearsal. Report it
            // after checking both recording drives and the encoded outputs.
            #[cfg(all(target_os = "macos", feature = "audit-encoder"))]
            if desk {
                monitor_result.verify(duration.unwrap() as u64 * 48_000, session.wav_frames())?;
            }
            #[cfg(target_os = "macos")]
            if gig && !camera_loss {
                // Correcting the duration must not excuse a camera stall.
                assert_eq!(state.holding_frames, 0, "Unexpected holding pictures");
            }
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        let ready = state.preview > 0;
        #[cfg(not(target_os = "macos"))]
        let ready = state.ready();
        if session.folder().is_none() && ready {
            #[cfg(target_os = "macos")]
            if flag("--stems") {
                use studio_audio::{PreRoll, programme::Mix};
                if !tone {
                    return Err("Stem checks require generated stereo pilots.");
                }
                let status = session.mix_status();
                if !mix_selected && status.mix.is_some() {
                    let mut mix = Mix::new(2)?;
                    mix.tracks.dry = [1, 2, 0, 0];
                    mix.preroll = PreRoll::Seconds15;
                    session.set_mix(mix)?;
                    mix_selected = true;
                    continue;
                }
                #[cfg(feature = "audit-encoder")]
                if desk && mix_selected && !status.pending && status.fresh() && monitoring.is_none()
                {
                    monitoring = Some(session.audit_monitor()?);
                }
                if !mix_selected || status.pending || status.preroll_frames < 48000 {
                    continue;
                }
            }
            if !pixels.iter().any(|p| *p != 0)
                || cfg!(target_os = "macos") && (pixels[0] < 210 || pixels[2] < 210)
            {
                return Err("Missing bars in preview");
            }
            if backup.is_some() {
                let same = studio_audio::BackupFolder::select(dest.clone())?;
                assert!(
                    session
                        .record_take(&dest, Some(Stream::Rehearsal), Some(&same))
                        .is_err()
                );
                assert!(session.folder().is_none() && session.stream_status().is_none());
            }
            if rehearsal {
                session.record_take(&dest, Some(Stream::Rehearsal), backup.as_ref())?;
            } else if secure {
                let port: u16 = std::env::var("STUDIO_CHECK_PORT").unwrap().parse().unwrap();
                let endpoint = Endpoint::parse(&format!("rtmps://127.0.0.1:{port}/live"))?;
                if flag("--probe") {
                    endpoint.check()?;
                }
                let key = std::env::var("STUDIO_CHECK_KEY").unwrap();
                let mut server = endpoint.with_key(&key)?;
                server.audio_fallback = gig;
                if gig {
                    server.secondary = test_secondary()?;
                }
                if desk {
                    session.record_take(&dest, Some(Stream::Remote(server)), backup.as_ref())?;
                } else {
                    session.stream_and_record(&dest, Stream::Remote(server))?;
                }
            } else if local {
                let port = std::env::var("STUDIO_CHECK_PORT").unwrap().parse().unwrap();
                let key = std::env::var("STUDIO_CHECK_KEY").unwrap();
                let mut server = LocalServer::new(port, &key)?;
                server.secondary = test_secondary()?;
                session.record_take(&dest, Some(Stream::Server(server)), backup.as_ref())?;
            } else {
                session.record(&dest)?;
            }
            assert!(session.record(&dest).is_err());
        }
        previous = state.preview;
        if state.active() && state.milliseconds >= 1200 && !marked {
            session.mark("Test cue")?;
            marked = true;
        }
        if (drive.is_some() || backup.is_some())
            && state.active()
            && state.milliseconds >= 8000
            && !later_cue
        {
            #[cfg(target_os = "macos")]
            if drive.as_deref() == Some("failed") && backup.is_some() {
                assert!(
                    matches!(session.master_status(), Some(MasterStatus::Failed(_))),
                    "primary failure hidden until backup closes"
                );
                let copy = session.backup().unwrap();
                assert!(copy.frames > 240000 && copy.result.is_none() && !copy.failed());
                println!(
                    "Primary failed while the independent copy was still advancing at {} frames",
                    copy.frames
                );
            }
            session.mark("After drive incident")?;
            later_cue = true;
        }
        if flag("--stop-stream") && state.milliseconds >= 3350 && !stopped {
            assert_eq!(session.stream_status(), Some(StreamStatus::Sending));
            session.stop_sending();
            stopped = true;
        }
        if interrupt && state.frames >= 200 {
            println!("INTERRUPT");
            std::thread::sleep(Duration::from_secs(8));
            return Err("Parent did not interrupt the fixture");
        }
        #[cfg(not(target_os = "macos"))]
        let complete = state.milliseconds
            >= if let Some(seconds) = duration {
                seconds * 1000
            } else if flag("--pressure") {
                15000
            } else if flag("--long") {
                12000
            } else {
                5500
            };
        #[cfg(target_os = "macos")]
        let complete = if let Some(seconds) = duration.filter(|_| gig) {
            state.active() && gig_complete(&state, seconds)
        } else {
            let ticks = if camera_loss {
                state.audio_buffers
            } else {
                state.frames
            };
            let requested = if let Some(seconds) = duration {
                seconds * 30
            } else if flag("--pressure") {
                450
            } else if flag("--long") {
                360
            } else {
                165
            };
            ticks >= requested
        };
        let complete = if drive.is_some() && !desk {
            state.milliseconds >= drive_seconds.unwrap() * 1000
        } else {
            complete
        };
        if !interrupt && complete && !session.stopping() {
            // End input before snapshotting the monitor. A delayed
            // capture callback may be working through several blocks.
            session.stop();
            #[cfg(all(target_os = "macos", feature = "audit-encoder"))]
            if desk {
                monitor_result.record(
                    monitoring
                        .take()
                        .ok_or("Missing silent monitor")
                        .and_then(studio_audio::headphones::MonitorAudit::finish),
                );
                println!(
                    "Desk stop requested at {} stereo frames, {} pictures written, {} skipped, {} holds",
                    state.soundcheck.frames,
                    state.frames,
                    state.movie_skipped,
                    state.holding_frames
                );
            }
            assert!(session.mark("Late cue").is_err());
        }
    }
    Err("Timed out waiting for video")
}

fn compare(a: &std::path::Path, b: &std::path::Path, frames: u64, failed_a: bool, failed_b: bool) {
    let read = |dir: &std::path::Path, name: &str| std::fs::read(dir.join(name)).unwrap();
    if !failed_a && !failed_b {
        // The two writers can checkpoint at different instants. Compare
        // every byte, including each finalised header, after both close.
        use std::io::Read;
        let mut first = vec![0u8; 96_000];
        let mut second = vec![0u8; first.len()];
        let mut left = frames;
        let mut part = 1;
        while left > 0 {
            let name = format!("Audio-{part:03}.wav");
            let mut x = std::fs::File::open(a.join(&name)).unwrap();
            let mut y = std::fs::File::open(b.join(&name)).unwrap();
            let n = left.min(86_400_000);
            let mut bytes = 60 + n as usize * 6;
            for f in [&x, &y] {
                assert_eq!(f.metadata().unwrap().len(), bytes as u64);
            }
            while bytes > 0 {
                let count = bytes.min(first.len());
                x.read_exact(&mut first[..count]).unwrap();
                y.read_exact(&mut second[..count]).unwrap();
                if bytes == 60 + n as usize * 6 {
                    assert_eq!(
                        u32::from_le_bytes(first[56..60].try_into().unwrap()) as u64,
                        n * 6
                    );
                }
                assert!(
                    first[..count] == second[..count],
                    "backup differs in {name} at block ending {} bytes before EOF",
                    bytes - count
                );
                bytes -= count;
            }
            left -= n;
            part += 1;
        }
        for dir in [a, b] {
            assert!(!dir.join(format!("Audio-{part:03}.wav")).exists());
        }
    } else {
        let primary = read(a, "Audio-001.wav");
        let backup = read(b, "Audio-001.wav");
        for (bytes, failed) in [(&primary, failed_a), (&backup, failed_b)] {
            if failed {
                assert!((96000..100800).contains(&((bytes.len() - 60) / 6)));
            } else {
                assert_eq!(bytes.len(), 60 + frames as usize * 6);
                assert_eq!(
                    u32::from_le_bytes(bytes[56..60].try_into().unwrap()) as usize,
                    bytes.len() - 60
                );
            }
        }
        let end = primary.len().min(backup.len());
        assert!(primary[60..end] == backup[60..end]);
    }
    if (!failed_a && !failed_b) || a.join("Stream.mp4").exists() {
        assert_eq!(read(a, "Cues.jsonl"), read(b, "Cues.jsonl"));
    }
    if a.join("Audio checks.txt").exists() {
        assert_eq!(read(a, "Audio checks.txt"), read(b, "Audio checks.txt"));
    }
}

fn audio_check(
    dest: &std::path::Path,
    folder: &studio_audio::BackupFolder,
) -> Result<(), &'static str> {
    use std::time::{Duration, Instant};
    let mut s = studio_audio::Session::check(studio_audio::Source::Tone);
    let failed_a = std::env::var("STUDIO_TEST_DRIVE").as_deref() == Ok("failed");
    let failed_b = std::env::var("STUDIO_TEST_BACKUP").as_deref() == Ok("failed");
    let mut late = false;
    let start = Instant::now();
    let mut marked = false;
    while start.elapsed() < Duration::from_secs(16) {
        std::thread::sleep(Duration::from_millis(15));
        let state = s.status();
        if let Some(e) = state.error {
            return Err(e);
        }
        if state.done {
            let b = state.backup.unwrap();
            let a = state.directory.unwrap();
            assert_eq!(b.saved(), !failed_b);
            assert_eq!(state.primary_failed, failed_a);
            assert!(marked && late && state.frames >= 144000);
            compare(&a, &b.directory, state.frames, failed_a, failed_b);
            let good = if failed_a { &b.directory } else { &a };
            let log = std::fs::read_to_string(good.join("Cues.jsonl")).unwrap();
            assert!(log.contains("Act one") && log.contains("Encore") && log.contains("stop"));
            println!(
                "Audio-only, {} stereo frames, matched PCM and verified surviving cues, main failed {failed_a}, backup failed {failed_b}",
                state.frames
            );
            return Ok(());
        }
        if state.format.is_some() && !s.armed() {
            let same = studio_audio::BackupFolder::select(dest.to_owned())?;
            assert!(s.record_with_backup(dest.into(), Some(same)).is_err());
            assert!(!s.armed());
            s.record_with_backup(dest.into(), Some(folder.clone()))?;
        }
        if state.frames >= 24000 && !marked {
            s.cue("Act one", "Main", Some(500))?;
            marked = true;
        }
        if state.frames >= 120000 && !late {
            s.cue("Encore", "Main", Some(2500))?;
            late = true;
        }
        if state.frames >= 144000 && !s.stopping() {
            s.stop()?;
        }
    }
    Err("Timed out waiting for WAV copies")
}

fn test_secondary() -> Result<Option<studio_video::Secondary>, &'static str> {
    let Ok(port) = std::env::var("STUDIO_TEST_SECONDARY_PORT") else {
        return Ok(None);
    };
    let port = port.parse::<u16>().map_err(|_| "Invalid test SRT port")?;
    let secret = std::env::var("STUDIO_TEST_SECONDARY_PASSPHRASE")
        .map_err(|_| "Missing test SRT passphrase")?;
    studio_video::Secondary::new(&format!("127.0.0.1:{port}"), "live/event-backup", &secret)
        .map(Some)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn a_held_picture_cannot_advance_the_generated_audio_clock_twice() {
        let mut state = studio_video::Status::default();
        // One pending writer acknowledgement, 367 omitted inputs replaced
        // by holds and six injected encoder stalls on a two-hour clock.
        state.soundcheck.frames = 215_634 * 1600;
        state.frames = 215_634 - 6 - 1;
        state.movie_skipped = 367 + 6;
        state.holding_frames = 367;
        assert_eq!(state.frames + state.movie_skipped as i64, 7200 * 30);
        assert_eq!(7200 * 48_000 - state.soundcheck.frames, 585_600);
        assert!(!gig_complete(&state, 7200));
        state.frames += 1;
        assert_eq!(expected_audio_buffers(&state, true), 215_634);
        state.holding_frames = 0;
        state.frames -= 367;
        assert_eq!(expected_audio_buffers(&state, true), 215_634);
        state.soundcheck.frames = 7200 * 48_000 - 1;
        assert!(!gig_complete(&state, 7200));
        state.soundcheck.frames += 1;
        assert!(gig_complete(&state, 7200));
    }

    #[cfg(feature = "audit-encoder")]
    #[test]
    fn a_stopped_monitor_keeps_its_failure_until_the_recordings_are_checked() {
        let mut evidence = MonitorEvidence::default();
        evidence.record(Err("Monitoring stopped"));
        assert_eq!(evidence.verify(48_000, 48_000), Err("Monitoring stopped"));
        assert!(MonitorEvidence::default().verify(48_000, 48_000).is_err());
    }

    #[cfg(feature = "audit-encoder")]
    #[test]
    #[should_panic(expected = "Silent monitor failed verification")]
    fn a_complete_recording_cannot_hide_a_bad_monitor_window() {
        let mut evidence = MonitorEvidence::default();
        evidence.record(Ok(studio_audio::headphones::MonitorReport {
            source_frames: 48_000,
            checked_windows: 20,
            bad_windows: 1,
            ..Default::default()
        }));
        evidence.verify(48_000, 48_000).unwrap();
    }
}
