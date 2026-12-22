"""Local, generated-only Mac comparison. Never attach to an existing OBS session."""
import argparse
import array
import hashlib
import json
import math
from operator import mul
import os
from pathlib import Path
import re
import runpy
import signal
import subprocess
import sys
import tempfile
import time
import uuid
import wave

HERE = Path(__file__).resolve().parent
OBS = runpy.run_path(str(HERE / "check-obs-mac.py"))
quiet_runs = runpy.run_path(str(HERE / "check-pilots.py"))["quiet_runs"]
ENCODER = "com.apple.videotoolbox.videoencoder.ave.avc"


def run(*args, cwd=None, timeout=60):
    return subprocess.check_output(args, cwd=cwd, timeout=timeout)


def material(home, seconds):
    native = HERE.parent / "crates/studio-video/native"
    run("clang", "-O2", "-fobjc-arc", "-fblocks", "-I", native, HERE / "pattern-source.m",
        native / "pattern.m", "-framework", "Foundation", "-framework", "CoreVideo",
        "-framework", "CoreMedia", "-o", home / "generate")
    env = dict(os.environ)
    env.pop("STUDIO_STRESS_PATTERN", None)
    subprocess.run([home / "generate"], cwd=home, env=env, check=True, timeout=30)
    ff = ["ffmpeg", "-v", "error", "-nostdin"]
    run(*ff, "-f", "rawvideo", "-pixel_format", "bgra", "-video_size", "1280x720",
        "-framerate", "30", "-i", "source.bgra", "-f", "f32le", "-ar", "48000",
        "-ac", "2", "-i", "source.f32", "-c:v", "qtrle", "-pix_fmt", "argb",
        "-c:a", "pcm_f32le", "cycle.mov", cwd=home)
    # Avoid any decoder loop/restart artefact near a sync pulse.
    run(*ff, "-stream_loop", str((seconds + 30) // 3), "-i", "cycle.mov", "-c", "copy",
        "input.mov", cwd=home)
    for raw, options in [
        ("source.bgra", ["-an", "-pix_fmt", "bgra", "-c:v", "rawvideo"]),
        ("source.f32", ["-vn", "-c:a", "pcm_f32le"]),
    ]:
        with (home / raw).open("rb") as src:
            expected = hashlib.file_digest(src, "sha256").hexdigest()
        actual = run(*ff, "-i", "input.mov", "-t", "3", *options, "-hash", "sha256",
                     "-f", "hash", "-", cwd=home).decode().strip().split("=")[-1]
        if actual != expected:
            raise RuntimeError(f"Lossless round trip failed for {raw}")
        (home / raw).unlink()
    # The 3 s cycle gets remuxed many times. Check the full audio packet
    # clock and the decoded signal at the joins before testing either recorder.
    source = home / "input.mov"
    packets = probe(source, "-select_streams", "a", "-show_entries", "packet=pts,duration")["packets"]
    assert packets and all(b["pts"] == a["pts"] + a["duration"] for a, b in zip(packets, packets[1:]))
    pcm = array.array("h", run(*ff, "-i", source, "-vn", "-f", "s16le", "-"))
    assert len(pcm) >= 96000*(seconds+10) and not quiet_runs(pcm, 32768)


def setup(home):
    # An isolated profile with one local file, no mixer or capture sources,
    # no stream service and WebSocket disabled.
    OBS["fixture"](home, 0, "")
    root = home / "Library/Application Support/obs-studio/basic"
    profile = root / "profiles/Studio"
    (profile / "basic.ini").write_text(f"""[General]
Name=Studio
[Video]
BaseCX=1280
BaseCY=720
OutputCX=1280
OutputCY=720
FPSCommon=30
[Audio]
SampleRate=48000
ChannelSetup=Stereo
[Output]
Mode=Advanced
[AdvOut]
RecType=Standard
RecFilePath={home}/recording
RecFormat2=mkv
RecTracks=1
RecEncoder={ENCODER}
RecAudioEncoder=CoreAudio_AAC
Track1Bitrate=320
""")
    (profile / "recordEncoder.json").write_text(json.dumps(
        dict(rate_control="CBR", bitrate=4000, keyint_sec=2, profile="high")))
    clip = dict(name="Pulse", uuid=str(uuid.uuid4()), id="ffmpeg_source",
                versioned_id="ffmpeg_source", mixers=1, volume=1.0,
                settings=dict(local_file=str(home / "input.mov"), is_local_file=True,
                              looping=False, restart_on_activate=True, hw_decode=False))
    item = dict(name=clip["name"], id=1, source_uuid=clip["uuid"], visible=True,
                scale=dict(x=1, y=1), align=5)
    scene = dict(name="Test", uuid=str(uuid.uuid4()), id="scene", versioned_id="scene",
                 settings=dict(items=[item]))
    (root / "scenes/Studio.json").write_text(json.dumps(dict(
        name=OBS["TITLE"], current_scene="Test", current_program_scene="Test",
        sources=[clip, scene], scene_order=[dict(name="Test")], current_transition="Cut")))


def obs_take(home, seconds):
    env = OBS["isolated_environment"](home)
    setup(home)
    if subprocess.run(["pgrep", "-x", "OBS"], capture_output=True).returncode != 1:
        raise RuntimeError("Leave the existing OBS session alone")
    original = OBS["config_hash"]()
    path = home / "obs.log"
    with path.open("wb") as log:
        proc = subprocess.Popen([OBS["OBS"], "--disable-updater", "--disable-shutdown-check",
                                 "--disable-missing-files-check", "--profile", "Studio",
                                 "--collection", OBS["TITLE"], "--startrecording"],
                                cwd=home, env=env, stdout=log, stderr=log)
        try:
            deadline = time.monotonic() + 25
            while proc.poll() is None and time.monotonic() < deadline:
                if list((home / "recording").glob("*.mkv")):
                    break
                time.sleep(.1)
            else:
                raise RuntimeError("Disposable OBS did not start recording")
            sample_process(proc, seconds, "OBS GUI")
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
                try:
                    proc.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
            if OBS["config_hash"]() != original:
                raise RuntimeError("OBS scene or profile contents changed during test")
            print("Original OBS profiles and scenes unchanged. Disposable OBS stopped.", flush=True)
    log = path.read_text(errors="replace")
    if (proc.returncode != 0 or "session created with hardware encoding" not in log
            or not re.search(r"bitrate:\s+4000\b", log)
            or not re.search(r"bitrate:\s+320\b", log)
            or "Total frames output:" not in log):
        raise RuntimeError("Check OBS hardware encoder, 4000/320 targets and clean stop")
    [recording] = (home / "recording").glob("*.mkv")
    return recording


def sample_process(proc, seconds, label):
    # Main process only. Exclude the first and last two seconds.
    start = time.monotonic()
    samples = []
    while (remaining := seconds - (time.monotonic() - start)) > 0:
        try:
            proc.wait(timeout=min(1, remaining))
            raise RuntimeError(f"{label} stopped early")
        except subprocess.TimeoutExpired:
            pass
        if 2 <= time.monotonic() - start <= seconds - 2:
            cpu, rss = run("ps", "-p", str(proc.pid), "-o", "time=,rss=").split()
            mins, secs = cpu.split(b":")
            samples.append((time.monotonic(), 60 * int(mins) + float(secs), int(rss)))
    if len(samples) > 1:
        t, c, _ = samples[0]
        end, final, _ = samples[-1]
        print(f"{label} main process · {(final-c)*100/(end-t):.1f}% of one core · "
              f"{max(rss for _, _, rss in samples)/1024:.0f} MiB peak sampled RSS", flush=True)


def record(home, exe, seconds):
    material(home, seconds)
    print("Exact BGRA and float stereo source verified", flush=True)
    env = dict(os.environ)
    env.pop("STUDIO_STRESS_PATTERN", None)
    with subprocess.Popen([exe, home, f"--seconds={seconds}"], stdout=subprocess.PIPE,
                          env=env, text=True) as proc:
        try:
            sample_process(proc, seconds - 1, "Studio engine")
            text, _ = proc.communicate(timeout=28)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    if proc.returncode or "Hardware H.264 confirmed" not in text:
        raise RuntimeError("Studio hardware capture failed")
    files = list(home.glob("Video test */Video-001.mp4")) or list(home.glob("Video test */Video.mp4"))
    [studio] = files
    print("Studio take complete", flush=True)
    return studio, obs_take(home, seconds)


def probe(path, *opts):
    return json.loads(run("ffprobe", "-v", "error", *opts, "-of", "json", path))


def pilots(pcm):
    # Integer cycles of both pilots in each complete 50 ms block. Count
    # the opening and ending windows separately from interior failures.
    n = 2400
    basis = [(tuple(math.sin(2*math.pi*f*i/48000) for i in range(n)),
              tuple(math.cos(2*math.pi*f*i/48000) for i in range(n))) for f in (440, 880)]

    pulse = [math.sin(2*math.pi*1000*i/48000) for i in range(n)]
    quadrature = [math.cos(2*math.pi*1000*i/48000) for i in range(n)]

    def without_pulse(channel):
        # A partial sync pulse leaks into the 880 Hz bin. Estimate its sine
        # and cosine coefficients only over the loud whole milliseconds.
        # Full-window pulses are already orthogonal to both pilot tones.
        on = [i for i in range(0, n, 48) if max(map(abs, channel[i:i+48])) > 6000]
        if not on or len(on) == n//48:
            return channel
        lo, hi = on[0], on[-1] + 48
        clean = list(channel)
        for vector in (pulse, quadrature):
            gain = 2 * sum(map(mul, channel[lo:hi], vector[lo:hi])) / (hi-lo)
            for j in range(lo, hi):
                clean[j] -= gain*vector[j]
        return clean

    def amplitude(channel, vectors):
        return math.hypot(*(sum(map(mul, channel, v)) for v in vectors))*2/n/32768

    blocks = []
    for i in range(0, len(pcm) - 2*n + 1, 2*n):
        readings = []
        for c in range(2):
            channel = without_pulse(pcm[i+c:i+2*n:2])
            readings.append((amplitude(channel, basis[c]), amplitude(channel, basis[1-c])))
        blocks.append(readings)
    return blocks


def analyse(path, label, seconds):
    streams = probe(path, "-show_streams")["streams"]
    [video] = [s for s in streams if s["codec_type"] == "video"]
    [audio] = [s for s in streams if s["codec_type"] == "audio"]
    assert (video["codec_name"], video["width"], video["height"]) == ("h264", 1280, 720)
    assert (audio["codec_name"], audio["sample_rate"], audio["channels"]) == ("aac", "48000", 2)
    packets = probe(path, "-select_streams", "a", "-show_entries",
                    "packet=pts_time,size")["packets"]
    pts = [float(p["pts_time"]) for p in packets]
    rate = 8*sum(int(p["size"]) for p in packets)/(len(pts)*1024/48000)
    drift = max(abs(t-pts[0]-i*1024/48000) for i, t in enumerate(pts))
    frames = probe(path, "-select_streams", "v", "-show_entries",
                   "frame=best_effort_timestamp_time")["frames"]
    times = [float(f["best_effort_timestamp_time"]) for f in frames]
    video_drift = max(abs(t-times[0]-i/30) for i, t in enumerate(times))
    first = probe(path, "-select_streams", "a", "-read_intervals", "%+#8",
                  "-show_entries", "frame=best_effort_timestamp_time")["frames"][0]
    start = float(first["best_effort_timestamp_time"])
    ff = ["ffmpeg", "-v", "error", "-nostdin", "-i", path]
    levels = run(*ff, "-vf", "crop=64:64:16:630,scale=1:1", "-fps_mode", "passthrough",
                 "-pix_fmt", "gray", "-f", "rawvideo", "-")
    assert len(levels) == len(times)
    pcm = array.array("h", run(*ff, "-vn", "-f", "s16le", "-"))
    loud = [max(map(abs,pcm[i:i+96]))>6000 for i in range(0,len(pcm),96)]
    pulses = [start+i/1000 for i in range(1,len(loud)) if loud[i] and not loud[i-1]]
    flashes = [times[i] for i in range(1,len(levels)) if levels[i]>180 and levels[i-1]<80]
    flashes = [t for t in flashes if times[0]+.5<t<times[-1]-.5]
    errors = [round(1000*(min(pulses,key=lambda t:abs(t-v))-v),1) for v in flashes]
    quiet = quiet_runs(pcm, 32768)
    # Recording can start partway through an existing flash. AAC priming
    # may turn its remaining tail into an apparent onset. Report the edge
    # separately and measure spacing only between complete interior pulses.
    onsets = [t for t in pulses if start + .1 <= t < start + len(pcm)/96000 - .1]
    intervals = [round(1000*(b-a), 1) for a, b in zip(onsets, onsets[1:]) if abs(b-a-1) > .002]
    opening = next(i for i, v in enumerate(pcm) if abs(v) >= 262) // 2
    windows = pilots(pcm)
    bad = [i for i, block in enumerate(windows)
           if any(not .02 < pilot < .06 or other > .015 for pilot, other in block)]
    print(f"{label} · {len(times)} pictures · {len(pts)} AAC packets · {rate/1000:.1f} kb/s · "
          f"max timestamp deviations {video_drift*1000:.2f} ms video, {drift*1000:.2f} ms audio")
    print(f"{len(errors)} pulses · audio minus flash {min(errors):+.1f} to {max(errors):+.1f} ms · "
          f"{len(windows)-len(bad)}/{len(windows)} stereo windows passed · exceptions {bad[:8]}", flush=True)
    # Compare in the common interior. Include encoder priming and shutdown
    # in the report above, but do not count them as mid-take dropouts.
    interior = [i for i in bad if 2 <= i < len(windows)-2]
    gaps = [round(1000*(b-a), 1) for a, b in zip(times, times[1:]) if b-a > .05]
    print(f"First signal at {opening/48:.2f} ms · long picture intervals {len(gaps)} · longest {max(gaps, default=0)} ms · "
          f"interior pilot failures {len(interior)}", flush=True)
    assert len(times) >= (seconds - 1)*30 and len(windows) >= (seconds - 1)*20
    assert len(errors) >= seconds - 2, "Missing sync flashes"
    assert drift < .0011, "Discontinuous AAC packet clock"
    print(f"Quiet runs (side, start ms, length ms) {quiet[:10]} · "
          f"irregular audio pulse intervals (ms) {intervals[:10]}", flush=True)
    return len(times), bool(quiet or intervals or interior)


def master(home, movie, frames):
    # Quantise the first second of the original float generator independently.
    raw = run("ffmpeg", "-nostdin", "-v", "error", "-i", home / "input.mov",
              "-t", "1", "-vn", "-f", "f32le", "-")
    pcm = bytearray()
    for x in array.array("f", raw):
        q = int(math.copysign(abs(x)*8388608 + .5, x))
        pcm.extend(q.to_bytes(3, "little", signed=True))
    assert len(pcm) == 48000*6
    with wave.open(str(movie.parent / "Audio-001.wav"), "rb") as wav:
        assert (wav.getnchannels(), wav.getsampwidth(), wav.getframerate()) == (2, 3, 48000)
        assert wav.getnframes() == frames*1600
        # Preview may have used one or more 1/30 s blocks before recording.
        first = wav.readframes(48000)
        offset = (pcm + pcm).find(first)
        assert 0 <= offset < len(pcm) and offset % (1600*6) == 0
        ref = pcm[offset:] + pcm[:offset]
        for start in range(48000, wav.getnframes(), 48000):
            count = min(48000, wav.getnframes()-start)
            assert wav.readframes(count) == ref[:6*count], f"WAV mismatch at {start}"
        print(f"All {wav.getnframes()} stereo frames match the source at 24 bits.", flush=True)


def compare(home, studio, obs, seconds):
    frames, studio_issue = analyse(studio, "Studio", seconds)
    master(home, studio, frames)
    _, obs_issue = analyse(obs, "OBS", seconds)
    for label, issue in [("Studio", studio_issue), ("OBS", obs_issue)]:
        print(f"{label} audio continuity · {'check interruption' if issue else 'passed'}")
    return not (studio_issue or obs_issue)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("--seconds", type=int, default=120)
    args = parser.parse_args()
    if sys.platform != "darwin" or not 10 <= args.seconds <= 300:
        parser.error("Run on Mac with a duration of 10 to 300 seconds")
    if not args.executable.is_file():
        parser.error("Build the movie-check example first")
    if not __debug__:
        parser.error("Keep Python assertions enabled")
    if subprocess.run(["pgrep", "-x", "OBS"], capture_output=True).returncode != 1:
        parser.error("Requires an idle Mac with OBS closed")
    with tempfile.TemporaryDirectory(prefix="studio-compare-") as tmp:
        folder = Path(tmp).resolve()
        files = record(folder, args.executable.resolve(), args.seconds)
        if not compare(folder, *files, args.seconds):
            sys.exit(2)
