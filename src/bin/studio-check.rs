//! Checks a running, disposable OBS fixture. No access to the user's OBS settings.
use sapflow_studio::obs::Session;
use std::path::Path;
use std::time::{Duration, Instant};
use studio_audio::{Session as Audio, Source, Status};
use studio_core::{Log, Show};

fn wait(audio: &Audio, ready: impl Fn(&Status) -> bool) -> Result<(), &'static str> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let state = audio.status();
        if let Some(e) = state.error {
            return Err(e);
        }
        if ready(&state) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err("Timed out waiting for the test recorder")
}

fn tone(dir: &Path) -> Result<Audio, &'static str> {
    let mut audio = Audio::check(Source::Tone);
    wait(&audio, |s| {
        s.format.is_some() && s.peaks[0] > 0.24 && s.peaks[1] > 0.12
    })?;
    audio.record(dir.to_owned())?;
    wait(&audio, |s| s.milliseconds() >= 100)?;
    Ok(audio)
}

fn main() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--interrupt-tone" {
        let audio = tone(Path::new(&args[2]))?;
        audio.cue("Before interruption", "Test", None)?;
        wait(&audio, |s| s.milliseconds() >= 1550)?;
        // The parent kills this disposable process once it sees the marker.
        println!("READY");
        std::thread::sleep(Duration::from_secs(6));
        return Err("Parent failed to interrupt the fixture");
    }
    if args.len() == 4 && args[1] == "--recover" {
        let ms = studio_audio::recover(Path::new(&args[2]), Path::new(&args[3]))
            .map_err(|_| "Recovery failed")?;
        println!("Recovered {ms} ms");
        return Ok(());
    }
    let port = std::env::var("STUDIO_CHECK_PORT")
        .map_err(|_| "Missing fixture port")?
        .parse::<u16>()
        .map_err(|_| "Invalid fixture port")?;
    let password =
        std::env::var("STUDIO_CHECK_PASSWORD").map_err(|_| "Missing fixture password")?;
    let fixture = std::env::args().nth(1).ok_or("Choose a fixture")?;
    let imported = Show::open(fixture.as_ref())?;
    let mut obs = Session::connect(port, &password)?;
    let state = obs.snapshot(Some("Amber"))?;
    if state.show.title != "Studio disposable test"
        || state.show.title != imported.title
        || state
            .show
            .scenes
            .iter()
            .map(|s| &s.name)
            .ne(imported.scenes.iter().map(|s| &s.name))
        || state.show.scenes[state.show.preview] != imported.scenes[imported.preview]
        || state.show.programme != imported.programme
        || state.streaming
        || state.recording_ms.is_none()
    {
        return Err("Expected recording fixture and matching collection");
    }
    let colour =
        |img: Option<&image::RgbaImage>| img.map(|i| i.get_pixel(i.width() / 2, i.height() / 2).0);
    let blue = colour(state.programme.as_ref()).ok_or("Missing programme frame")?;
    let amber = colour(state.preview.as_ref()).ok_or("Missing preview frame")?;
    if blue[2] <= blue[0] || amber[0] <= amber[2] {
        return Err("Unexpected scene colours");
    }
    let mut audio = tone(
        Path::new(&fixture)
            .parent()
            .ok_or("Missing test directory")?,
    )?;
    audio.cue("Opening", "Blue", state.recording_ms)?;
    let mut log = Log::default();
    log.mark(0, "Opening", "Blue", state.recording_ms)?;
    let start = std::time::Instant::now();
    let target = state.switch.ok_or("Missing switch")?;
    obs.take(&target)?;
    std::thread::sleep(std::time::Duration::from_millis(2500));
    let after = obs.snapshot(None)?;
    if after.show.scenes[after.show.programme].name != "Amber"
        || colour(after.programme.as_ref()) != Some(amber)
        || obs.take(&target).is_ok()
    {
        return Err("Switch, programme readback or stale command check failed");
    }
    log.mark(
        start.elapsed().as_millis() as u64,
        "Act one",
        "Amber",
        after.recording_ms,
    )?;
    audio.cue("Act one", "Amber", after.recording_ms)?;
    drop(obs);
    let disconnected = audio.status().milliseconds();
    wait(&audio, |s| s.milliseconds() >= disconnected + 1000)?;
    audio.cue("After disconnect", "Local", None)?;
    audio.stop()?;
    wait(&audio, |s| s.done)?;
    println!(
        "Independent audio advanced through OBS disconnect, {} ms",
        audio.status().milliseconds()
    );
    let marks: serde_json::Value = serde_json::from_slice(&log.export()).unwrap();
    let rec_delta = marks[1]["recording_ms"]
        .as_u64()
        .ok_or("Lost recording")?
        .checked_sub(marks[0]["recording_ms"].as_u64().unwrap())
        .ok_or("Recording restarted")?;
    if rec_delta < 500 || after.streaming {
        return Err("Inconsistent recording clock or stream");
    }
    println!("Recording advanced {rec_delta} ms");
    println!(
        "PASS · collection import, authenticated OBS, two decoded frames, recording cue times, switch, picture readback, stale switch refused"
    );
    Ok(())
}
