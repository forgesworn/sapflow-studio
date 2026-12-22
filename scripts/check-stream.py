"""Generated A/V only. Exercise Studio's private stream and a separate Sapflow process."""
import hashlib
import json
from http.client import HTTPConnection
import os
from pathlib import Path
import re
import runpy
import secrets
import socket
import subprocess
import sys
import tempfile
import time

video = runpy.run_path(str(Path(__file__).with_name("check-video.py")))
portable = runpy.run_path(str(Path(__file__).with_name("check-portable.py")))
host = "127.0.0.1"


def local_check(root, skipped=()):
    if list(root.glob("Video test */Video-001.mkv")) or list(root.glob("Video test */Video.mkv")):
        return portable["local"](root)
    return video["check"](root, skipped=skipped)


def check_private(exe, silent):
    with tempfile.TemporaryDirectory(prefix="studio-rehearsal-") as tmp:
        root = Path(tmp)
        args = ["--silent"] if silent else ["--long"]
        subprocess.run([exe, tmp, "--rehearse", *args], check=True, timeout=25)
        if list(root.glob("Video test */Video-001.mkv")) or list(root.glob("Video test */Video.mkv")):
            return portable["rehearsal"](root, silent)
        frames = video["check"](root, silent=silent)
        [copy] = root.glob("Video test */Stream.mp4")
        received = video["measure"](str(copy), "Rehearsal", frames-1, silent, stream=True)
        assert received in (frames-1, frames)
        if not silent:
            video["attack"](copy.with_name("Audio-001.wav"), copy)
            assert frames >= 360  # exercise a rotating window


def port(kind=socket.SOCK_STREAM):
    with socket.socket(socket.AF_INET, kind) as probe:
        probe.bind((host, 0))
        return probe.getsockname()[1]


def get(http, path):
    conn = HTTPConnection(host, http, timeout=2)
    try:
        conn.request("GET", path)
        response = conn.getresponse()
        body = response.read(8 << 20)
        return body if response.status == 200 else b""
    finally:
        conn.close()


def wait_for(read, timeout=7):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        try:
            result = read()
            if result:
                return result
        except OSError:
            pass
        time.sleep(.12)
    raise TimeoutError("Timed out waiting for local Sapflow")


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=4)


def check_server(exe, server, mode, secure=None):
    with tempfile.TemporaryDirectory(prefix="studio-server-") as tmp:
        root = Path(tmp)
        http, rtmp = port(), port()
        if secure:
            rtmp = secure[0]
        assert http != rtmp
        password = secrets.token_hex(16)
        settings = dict(SAPFLOW_HTTP_ADDR=f"{host}:{http}", SAPFLOW_HTTP_THREADS="2",
                        SAPFLOW_RTMP_ADDR=f"{host}:{rtmp}", SAPFLOW_SRT_ADDR=f"{host}:{port(socket.SOCK_DGRAM)}",
                        SAPFLOW_RECORDINGS=str(root / "recordings"), SAPFLOW_RECONNECT_GRACE="1",
                        SAPFLOW_PUBLISH_USER="studio", SAPFLOW_PUBLISH_PASS=password)
        base = "/live/event-studio/"
        with (root / "server.log").open("wb") as log, subprocess.Popen(
                [server], env=settings, cwd=tmp, stdout=log, stderr=log) as receiver:
            try:
                def ready():
                    assert receiver.poll() is None, "Sapflow exited at startup"
                    with socket.create_connection((host, rtmp), timeout=.25):
                        return True

                wait_for(ready)
                client = dict(os.environ, STUDIO_CHECK_PORT=str(rtmp),
                              STUDIO_CHECK_KEY=f"event-studio?user=studio&pass={password if mode!='refuse' else 'wrong'}")
                movie_gap, stream_gap = (), ()
                if mode == "encoder":
                    # Independent Mac encoders. The other picture path must
                    # remain intact through each generated six-frame gap.
                    client["STUDIO_TEST_ENCODER"] = "1"
                    client["STUDIO_STRESS_PATTERN"] = "1"
                    movie_gap, stream_gap = range(72, 78), range(102, 108)
                    mode = "deliver"
                if mode == "drive":
                    # Only the generated publisher sees low space. The independent
                    # loopback receiver must keep getting the complete show.
                    client["STUDIO_TEST_DRIVE"] = "low"
                    mode = "deliver"
                if mode == "viewer":
                    client.update(STUDIO_VIEWER_PORT=str(http), STUDIO_TEST_LOSS="1")
                flags = {"viewer": ["--viewer-loss", "--seconds=14"], "deliver": ["--long"], "refuse": ["--expect-failure"],
                         "disconnect": ["--expect-retry"], "stop": ["--stop-stream"]}[mode]
                if secure:
                    client = dict(secure[1], STUDIO_CHECK_KEY=client["STUDIO_CHECK_KEY"])
                    flags = ["--secure","--probe","--"+secure[2]]
                else:
                    flags = ["--local", *flags]
                with subprocess.Popen([exe, tmp, *flags], env=client) as publisher:
                    try:
                        if mode != "refuse":
                            master = wait_for(lambda: get(http, base+"index.m3u8"))
                            assert b"avc1." in master and b"mp4a.40.2" in master and b"stream.m3u8" in master
                        if mode == "deliver":
                            def playlist():
                                assert publisher.poll() is None, "Publisher stopped before HLS"
                                text = get(http, base+"stream.m3u8").decode("utf8")
                                segments = re.findall(r"^[0-9a-f]+_seg[0-9]+\.mp4$", text, re.M)
                                return (text, segments) if len(segments) >= 5 else None

                            text, segments = wait_for(playlist, 9)
                            [init] = re.findall(r'#EXT-X-MAP:URI="([0-9a-f]+_init\.mp4)"', text)
                            assert "#EXT-X-PART:" in text and "#EXT-X-DISCONTINUITY\n" not in text
                            with (root / "viewer.mp4").open("xb") as output:
                                for name in [init, *segments]:
                                    chunk = get(http, base+name)
                                    assert len(chunk) > 100
                                    output.write(chunk)
                            assert publisher.poll() is None
                            if list(root.glob("Video test */Video-001.mkv")) or list(root.glob("Video test */Video.mkv")):
                                assert not stream_gap, "Encoder test requires Mac hardware"
                                portable["received"](root / "viewer.mp4", "HLS during send", minimum=3)
                            else:
                                video["measure"](str(root / "viewer.mp4"), "HLS during send", 149,
                                                 stream=True, skipped=stream_gap)
                                [master] = root.glob("Video test */Audio-001.wav")
                                video["attack"](master, root / "viewer.mp4")
                        elif mode == "disconnect":
                            stop(receiver)
                        assert publisher.wait(timeout=22) == 0
                    finally:
                        stop(publisher)
                if mode == "viewer":
                    # movie-check verifies the decoded HLS channel losses and
                    # the independent local WAV alerts against the test pattern.
                    [wav] = root.glob("Video test */Audio-001.wav")
                    assert (wav.stat().st_size - 60) // 6 >= 14 * 48000
                elif client.get("STUDIO_TEST_DRIVE") == "low":
                    [wav] = root.glob("Video test */Audio-001.wav")
                    frames = (wav.stat().st_size - 60) // 6
                    assert frames >= 12 * 48000
                    if list(root.glob("Video test */Video-001.mp4")) or list(root.glob("Video test */Video.mp4")):
                        frames //= 1600
                    assert b"After drive incident" in wav.with_name("Cues.jsonl").read_bytes()
                    print("Low space during server broadcast", flush=True)
                else:
                    frames = local_check(root, movie_gap)
                assert not list(root.glob("Video test */Stream.mp4"))
                [cues] = root.glob("Video test */Cues.jsonl")
                assert password.encode() not in cues.read_bytes()
                if mode in ("deliver", "stop"):
                    def recorded():
                        return list(root.glob("recordings/live/event-studio/*.mp4"))
                    [recording] = wait_for(recorded)
                    if list(root.glob("Video test */Video-001.mkv")) or list(root.glob("Video test */Video.mkv")):
                        portable["received"](recording, "Sapflow recording", samples=frames, stopped=mode=="stop")
                        if secure and secure[2] == "pressure":
                            portable["pressure"](recording)
                        print("Server check passed", mode, flush=True)
                        return
                    minimum = frames-1 if mode == "deliver" else 60
                    received = video["measure"](str(recording), "Sapflow recording", minimum,
                                                stream=True, skipped=stream_gap)
                    [master] = root.glob("Video test */Audio-001.wav")
                    video["attack"](master, recording)
                    assert received <= frames
                    if stream_gap or secure and secure[2]=="pressure":
                        originals = list(root.glob("Video test */Video-001.mp4")) or list(root.glob("Video test */Video.mp4"))
                        [original]=originals
                        def rates(path):
                            streams=json.loads(video["decode"]("ffprobe","-v","error","-show_streams","-of","json",path))["streams"]
                            return {s["codec_name"]:int(s["bit_rate"]) for s in streams if s.get("codec_type") in ("video","audio") and "bit_rate" in s}
                        local,remote=rates(original),rates(recording)
                        print("Measured local and received bitrates",local,remote,flush=True)
                        if stream_gap:
                            assert received == frames
                            video["stream_length"](master, recording)
                        else:
                            assert remote["h264"] < local["h264"]*.88
                        assert min(remote["aac"],local["aac"]) >= 290000
                        assert remote["aac"] >= local["aac"]*.94
                    if mode == "stop":
                        assert received < frames-45, "Sending continued after Stop sending only"
                elif mode == "refuse":
                    assert not list(root.glob("recordings/live/**/*.mp4"))
                print("Server check passed", mode, flush=True)
            finally:
                stop(receiver)


if __name__ == "__main__":
    exe, server = [str(Path(p).resolve()) for p in sys.argv[1:3]]
    print("Sapflow SHA-256", hashlib.sha256(Path(server).read_bytes()).hexdigest(), flush=True)
    for mode in sys.argv[3:] or ["deliver", "private", "silent", "refuse", "stop", "disconnect"]:
        if mode in ("private", "silent"):
            check_private(exe, mode == "silent")
        else:
            check_server(exe, server, mode)
