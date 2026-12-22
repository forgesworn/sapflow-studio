"""Generated media only. Run with movie-check and sapflow release binary paths.

Run both cases by default, or name disconnect or refuse as a third argument.
Two isolated loopback receivers verify the separate RTMP and encrypted SRT
destinations. This does not test a public switch or an independent uplink.
"""
import argparse
from array import array
from contextlib import ExitStack
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import socket
import subprocess
import tempfile

stream = runpy.run_path(str(Path(__file__).with_name("check-stream.py")))
host, port, get = stream["host"], stream["port"], stream["get"]
stop, wait_for = stream["stop"], stream["wait_for"]
video, portable = stream["video"], stream["portable"]


def verify(root):
    [recording] = root.glob("recordings/live/event-backup/*.mp4")
    [master] = root.glob("Video test */Audio-001.wav")
    frames = (master.stat().st_size - 60) // 6
    assert 12 * 48000 <= frames <= 13 * 48000, ("local WAV length", frames)
    probe = json.loads(video["decode"](
        "ffprobe", "-v", "error", "-show_streams", "-show_packets", "-show_entries",
        "stream=codec_name,sample_rate,channels,time_base:packet=pts", "-of", "json", recording))
    [track] = probe["streams"]
    assert (track["codec_name"], track["sample_rate"], track["channels"], track["time_base"]) == (
        "aac", "48000", 2, "1/48000"), track
    pts = [int(packet["pts"]) for packet in probe["packets"]]
    assert pts and all(b - a == 1024 for a, b in zip(pts, pts[1:])), "non-contiguous AAC"
    if (master.parent / "Video-001.mp4").exists() or (master.parent / "Video.mp4").exists():
        video["stream_length"](master, recording)
        video["attack"](master, recording)
        video["stereo"](recording)
    else:
        pcm = array("f", video["decode"]("ffmpeg", "-nostdin", "-v", "error", "-i", recording,
                                         "-map", "0:a", "-f", "f32le", "-"))
        assert 0 <= len(pcm) // 2 - 1024 - frames < 1024, ("portable AAC length", len(pcm), frames)
        pcm = pcm[2048:2048 + frames * 2]
        assert not portable["quiet_runs"](pcm, 1), "secondary pilot gap"
        portable["tones"](pcm)
    print(f"Secondary recording covered {frames / 48000:.3f} s, {len(pts)} contiguous AAC packets, "
          "440 and 880 Hz stereo pilots verified", flush=True)


def check(exe, server, mode):
    print("Primary RTMP", mode, flush=True)
    with tempfile.TemporaryDirectory(prefix="studio-secondary-") as tmp, ExitStack() as scope:
        root = Path(tmp)
        primary_http, rtmp, secondary_http = port(), port(), port()
        srt, other = port(socket.SOCK_DGRAM), port(socket.SOCK_DGRAM)
        assert len({primary_http, rtmp, secondary_http}) == 3 and srt != other
        secret = secrets.token_hex(24)
        password = secrets.token_hex(16)

        def receive(http, udp, tcp, **env):
            settings = dict(SAPFLOW_HTTP_ADDR=f"{host}:{http}", SAPFLOW_HTTP_THREADS="2",
                            SAPFLOW_RTMP_ADDR=tcp, SAPFLOW_SRT_ADDR=f"{host}:{udp}",
                            SAPFLOW_RECONNECT_GRACE="1", **env)
            proc = subprocess.Popen([server], cwd=root, env=settings,
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            scope.callback(stop, proc)

            def ready():
                assert proc.poll() is None, "Sapflow failed to start"
                with socket.create_connection((host, http), timeout=.25):
                    return True

            wait_for(ready)
            return proc

        primary = receive(primary_http, other, f"{host}:{rtmp}", SAPFLOW_PUBLISH_USER="studio",
                          SAPFLOW_PUBLISH_PASS=password)
        secondary = receive(secondary_http, srt, "off", SAPFLOW_OPEN_PUBLISH="1",
                            SAPFLOW_SRT_PASSPHRASE=secret, SAPFLOW_SRT_ENCRYPTION="required",
                            SAPFLOW_RECORDINGS=str(root / "recordings"))
        client = {k: v for k, v in os.environ.items() if not k.startswith(("SAPFLOW_", "STUDIO_"))}
        key = "wrong" if mode == "refuse" else password
        client.update(STUDIO_CHECK_PORT=str(rtmp), STUDIO_CHECK_KEY=f"event-studio?user=studio&pass={key}",
                      STUDIO_TEST_SECONDARY_PORT=str(srt), STUDIO_TEST_SECONDARY_PASSPHRASE=secret)
        expect = "--expect-retry" if mode == "disconnect" else "--expect-failure"
        publisher = subprocess.Popen([exe, root, "--local", "--long", expect], env=client)
        scope.callback(stop, publisher)

        def segments():
            assert secondary.poll() is None and publisher.poll() is None, "secondary ended early"
            text = get(secondary_http, "/live/event-backup/stream.m3u8")
            return set(re.findall(rb"^[0-9a-f]+_seg[0-9]+\.mp4$", text, re.M))

        if mode == "disconnect":
            master = wait_for(lambda: get(primary_http, "/live/event-studio/index.m3u8"))
            assert b"avc1." in master and b"mp4a.40.2" in master, "primary A/V never reached HLS"
        backup = wait_for(lambda: get(secondary_http, "/live/event-backup/index.m3u8"))
        assert b"mp4a.40.2" in backup and b"avc1." not in backup, "expected AAC-only HLS"
        wait_for(lambda: len(segments()) >= 2)
        if mode == "disconnect":
            # Stop only the confirmed live primary. Keep the SRT receiver up.
            assert primary.poll() is None
            stop(primary)
            print("Stopped the live RTMP receiver", flush=True)
        else:
            assert not get(primary_http, "/live/event-studio/index.m3u8")
        before = segments()
        wait_for(lambda: len(segments() - before) >= 3)
        print("Three further audio-only HLS segments reached the secondary", flush=True)
        assert publisher.wait(timeout=23) == 0
        stop(secondary)
        verify(root)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O so validation remains enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("movie_check", type=Path)
    parser.add_argument("sapflow", type=Path)
    parser.add_argument("case", nargs="?", choices=("disconnect", "refuse"))
    args = parser.parse_args()
    for case in [args.case] if args.case else ["disconnect", "refuse"]:
        check(args.movie_check.resolve(strict=True), args.sapflow.resolve(strict=True), case)
