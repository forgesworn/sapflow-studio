"""Endurance check. Only generated sources, isolated TLS and native Sapflow on loopback."""
import concurrent.futures
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

tls = runpy.run_path(str(Path(__file__).with_name("check-rtmps.py")))
stream = tls["stream"]
host = stream["host"]
port, stop = stream["port"], stream["stop"]
base = "/live/event-studio/"


def forward(sock, context, rtmp, done, duration, outage, lead):
    start = time.monotonic()
    # Exercise a second, independent stall after restoring video from a
    # longer cut. Leave room for both keyframes and the viewer check.
    pauses = [17 + lead + (12 if outage else 0)]
    offset = int(os.environ.get("STUDIO_TEST_CUT_OFFSET_MS", 0))
    assert 0 <= offset < 1000
    drops = [5 + lead + offset / 1000]
    if duration >= 600:
        drops.extend([duration // 2, duration - 90])
        pauses.append(duration - 65)
    rejects = 0
    blackout_until = 0
    delay_handshake = False
    count = 0
    sock.settimeout(.5)
    while not done.is_set():
        try:
            # Decide availability at arrival, not before a blocking accept.
            if not select.select([sock], [], [], .5)[0]:
                continue
            if rejects or time.monotonic() < blackout_until:
                # Network is still down during TLS, before publication.
                peer, _ = sock.accept()
                peer.close()
                rejects = max(0, rejects - 1)
                print(f"{time.monotonic()-start:.2f}s rejecting TLS connection", flush=True)
                continue
            if delay_handshake:
                # Accept the first retry, but only after enough sound has
                # accumulated to exceed the opening picture's budget.
                done.wait(1.05)
                delay_handshake = False
            peer = tls["accept"](sock, context)
        except TimeoutError:
            continue
        count += 1
        limited = time.monotonic()
        sent = 0
        print(f"{time.monotonic()-start:.2f}s TLS connection {count}", flush=True)
        with peer, socket.create_connection((host, rtmp), timeout=5) as origin:
            try:
                while not done.is_set():
                    t = time.monotonic()-start
                    if drops and t > drops[0]:
                        drops.pop(0)
                        if outage and count == 1:
                            if outage in ("--blackout", "--retained", "--slow"):
                                blackout_until = time.monotonic() + 7
                            elif outage == "--late":
                                delay_handshake = True
                            else:
                                rejects = 4
                        print(f"{t:.2f}s cutting network", flush=True)
                        break
                    if pauses and t > pauses[0]:
                        pauses.pop(0)
                        print(f"{t:.2f}s blocking uplink for 2.45s", flush=True)
                        done.wait(2.45)
                    ready = [peer] if peer.pending() else select.select([peer, origin], [], [], .5)[0]
                    for source in ready:
                        block = source.recv(65536)
                        if not block:
                            raise EOFError
                        # Meter the first eight seconds of upstream RTMP
                        # payload on the resumed connection at 512 kb/s.
                        if outage == "--slow" and count == 2 and source is peer and time.monotonic() - limited < 8:
                            sent += len(block)
                            done.wait(max(0, limited + sent / 64000 - time.monotonic()))
                        (origin if source is peer else peer).sendall(block)
            except (EOFError, ConnectionError):
                pass
    assert not drops and not pauses and count >= 4, (count, drops, pauses)
    if outage == "--late":
        assert count >= 6, "Expected a late A/V connection followed by audio-only recovery"


def report(path):
    info = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-show_entries", "stream=codec_name,channels,sample_rate,bit_rate,duration",
        "-of", "json", path], timeout=20))["streams"]
    audio = next(s for s in info if s["codec_name"] == "aac")
    assert (audio["channels"], audio["sample_rate"]) == (2, "48000")
    return info


def check_pilots(verify, recording):
    # Do not collect a whole performance as PCM in memory. The independent
    # decoder and sample verifier must both complete successfully.
    with subprocess.Popen(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-i", recording,
                           "-vn", "-f", "f32le", "-"], stdout=subprocess.PIPE) as decoder:
        try:
            subprocess.run([verify, "--pilots"], stdin=decoder.stdout, check=True, timeout=240)
            assert decoder.wait(timeout=10) == 0
        finally:
            stop(decoder)


def listen(root, http, seen):
    # Sample each new HLS initialisation with an external decoder, independently
    # of the publisher, and retain the most recent completed segment name.
    text = stream["get"](http, base+"stream.m3u8").decode()
    names = re.findall(r'(?m)^#EXT-X-MAP:URI="([0-9a-f]+_init\d*\.mp4)"|^([0-9a-f]+_seg\d+\.mp4)$', text)
    init = None
    for header, name in names:
        if header:
            init = header
        elif init and init not in seen:
            start = stream["get"](http, base+init)
            media = stream["get"](http, base+name)
            if not start or not media:
                continue
            sample = root / "sample.mp4"
            sample.write_bytes(start+media)
            info = report(sample)
            pcm = subprocess.check_output(["ffmpeg", "-nostdin", "-v", "error", "-i", sample,
                                           "-vn", "-f", "s16le", "-"], timeout=10)
            assert len(pcm) >= 4096 and any(pcm)
            seen[init] = len(info)
            print("Live HLS", name, info, flush=True)
    return next((name for _, name in reversed(names) if name), None)


def run(exe, server, duration, root, outage=False, audience=None):
    assert (55 if outage else 40) <= duration <= 5400
    assert shutil.disk_usage(root).free > (duration * 3_000_000 + (2 << 30))
    http, rtmp = port(), port()
    password = secrets.token_hex(16)
    context = tls["certificates"](root, False)
    verify = root / "verify-gig"
    subprocess.run(["cc", "-O2", "-Wall", "-Werror", Path(__file__).with_suffix(".c"), "-o", verify],
                   check=True, timeout=30)
    grace = 12 if outage == "--retained" else 4
    settings = dict(SAPFLOW_HTTP_ADDR=f"{host}:{http}", SAPFLOW_HTTP_THREADS="2",
                    SAPFLOW_RTMP_ADDR=f"{host}:{rtmp}", SAPFLOW_SRT_ADDR=f"{host}:{port(socket.SOCK_DGRAM)}",
                    SAPFLOW_RECORDINGS=str(root / "recordings"), SAPFLOW_RECONNECT_GRACE=str(grace),
                    SAPFLOW_PUBLISH_USER="studio", SAPFLOW_PUBLISH_PASS=password)
    with socket.socket() as sock, (root/"server.log").open("wb") as log:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 32768)
        sock.bind((host, 0))
        sock.listen(3)
        client = dict(os.environ, STUDIO_CHECK_KEY="event-studio?user=studio&pass="+password,
                      STUDIO_VIEWER_PORT=str(http), STUDIO_CHECK_PORT=str(sock.getsockname()[1]), SSL_CERT_FILE=str(root/"ca.pem"),
                      STUDIO_STRESS_PATTERN="1", STUDIO_TEST_ENCODER="1")
        if audience:
            client["STUDIO_TEST_MARKERS"] = "1"
        # Only the timed seven-second failures guarantee five seconds
        # without fresh sound. Four rejected retries can recover sooner.
        if outage in ("--blackout", "--retained", "--slow"):
            client["STUDIO_TEST_OUTAGE"] = "1"
        client.pop("SSL_CERT_DIR", None)
        done = threading.Event()
        receiver = subprocess.Popen([server], cwd=root, env=settings, stdout=log, stderr=log)
        pressure = []
        try:
            def ready():
                assert receiver.poll() is None
                with socket.create_connection((host, rtmp), timeout=.3):
                    return True
            stream["wait_for"](ready)
            with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
                # Give the real player time to fill its buffer before cutting the link.
                lead = 10 if audience else 0
                work = pool.submit(forward, sock, context, rtmp, done, duration, outage, lead)
                start = time.monotonic()
                seen, previous, updated, gap = {}, None, start, 0
                next_report = 300
                bursts = [15 + lead + (12 if outage else 0)] + ([duration//2-3, duration-67] if duration >= 600 else [])
                try:
                    publisher = subprocess.Popen([exe, root, "--secure", "--gig", f"--seconds={duration}"], env=client)
                    try:
                        while publisher.poll() is None:
                            now = time.monotonic()
                            assert now-start < duration+35 and receiver.poll() is None
                            if work.done():
                                work.result()
                            if bursts and now-start > bursts[0]:
                                bursts.pop(0)
                                print(f"{now-start:.2f}s loading four CPU workers for 8s", flush=True)
                                for _ in range(4):
                                    pressure.append(subprocess.Popen([sys.executable, "-c",
                                        "import time; end=time.monotonic()+8\nwhile time.monotonic()<end: pass"]))
                            if now-start >= next_report:
                                next_report += 300
                                print(f"{now-start:.1f}s, previous HLS segment {previous}, peak update interval {gap:.2f}s", flush=True)
                            segment = listen(root, http, seen)
                            if segment and audience:
                                audience.observe(http, start)
                            if segment and segment != previous:
                                gap = max(gap, now-updated)
                                previous, updated = segment, now
                            time.sleep(.45)
                    finally:
                        stop(publisher)
                finally:
                    done.set()
                print(f"Elapsed {time.monotonic()-start:.2f}s, longest observed interval between fresh segments {gap:.2f}s", flush=True)
                work.result()
                assert publisher.returncode == 0
                assert 1 in seen.values() and list(seen.values())[-1] == 2
                assert updated-start > duration-5
                if audience:
                    audience.finish()
            time.sleep(grace + 1)
            [take] = root.glob("Video test *")
            wav = sorted(take.glob("Audio-*.wav"))
            frames = [(p.stat().st_size-60)//6 for p in wav]
            print("WAV frames per file", frames, flush=True)
            assert sum(frames) >= duration * 48000 and all(n == 86400000 for n in frames[:-1])
            subprocess.run([verify, *wav], check=True, timeout=120, env=client)
            print("Local movie", report(take/"Video.mp4"), flush=True)
            recordings = sorted(root.glob("recordings/live/event-studio/*.mp4"))
            received = 0
            for path in recordings:
                info = report(path)
                print("Receiver", info, flush=True)
                assert int(next(s["bit_rate"] for s in info if s["codec_name"] == "aac")) > 280000
                count = subprocess.check_output(["ffprobe", "-v", "error", "-select_streams", "a",
                    "-count_packets", "-show_entries", "stream=nb_read_packets", "-of", "csv=p=0", path],
                    timeout=120)
                received += int(count) * 1024
                check_pilots(verify, path)
            print(f"Received {received} AAC samples per channel, {(sum(frames)-received)/48000:.3f}s shorter than WAV including codec padding", flush=True)
            tolerance = 5 if duration >= 600 else .25
            assert abs(sum(frames)-received) < tolerance * 48000
            assert recordings and password.encode() not in (take/"Cues.jsonl").read_bytes()
        finally:
            done.set()
            for job in pressure:
                stop(job)
            stop(receiver)


if __name__ == "__main__":
    if len(sys.argv) not in (4, 5) or sys.argv[4:] not in ([], ["--outage"], ["--blackout"], ["--retained"], ["--slow"], ["--late"]):
        sys.exit("Usage: check-gig.py MOVIE_CHECK SAPFLOW SECONDS [--outage|--blackout|--retained|--slow|--late]")
    with tempfile.TemporaryDirectory(prefix="studio-gig-") as scratch:
        run(*(str(Path(s).resolve()) for s in sys.argv[1:3]), int(sys.argv[3]), Path(scratch), sys.argv[4] if len(sys.argv) == 5 else None)
