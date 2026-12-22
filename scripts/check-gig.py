"""Endurance check. Only generated sources, isolated TLS and native Sapflow on loopback."""
import concurrent.futures
from contextlib import ExitStack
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
    blackout = int(os.environ.get("STUDIO_TEST_BLACKOUT_SECONDS", "7"))
    assert 7 <= blackout <= 10
    drops = [5 + lead + offset / 1000]
    drain_cut = "STUDIO_TEST_DRAIN_CUT" in os.environ
    if drain_cut:
        assert outage == "--retained" and duration >= 75 and not lead
        # Throttle the resumed connection then cut it again while the
        # retained music is still draining. The spare must remain untouched.
    cut_bytes = 0
    if "STUDIO_TEST_RESTORE_COOLDOWN" in os.environ:
        assert duration >= 175 and not lead and "STUDIO_TEST_RELAY_FAULT" in os.environ
        pauses.append(89)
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
                    if drain_cut and count == 2 and sent >= 48_000:
                        # Relative to actual admission, including after the
                        # longest blackout. Never count a failed handshake.
                        cut_bytes = sent
                        print(f"{t:.2f}s cutting resumed upload after {sent} bytes", flush=True)
                        break
                    if drops and t > drops[0]:
                        drops.pop(0)
                        if outage and count == 1:
                            if outage in ("--blackout", "--retained", "--slow"):
                                blackout_until = time.monotonic() + blackout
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
                        throttle = (outage == "--slow" or drain_cut) and count == 2 and source is peer
                        block = source.recv(2048 if throttle else 65536)
                        if not block:
                            raise EOFError
                        # Meter the first eight seconds of upstream RTMP
                        # payload on the resumed connection at 512 kb/s.
                        if throttle and time.monotonic() - limited < 8:
                            sent += len(block)
                            done.wait(max(0, limited + sent / 64000 - time.monotonic()))
                        (origin if source is peer else peer).sendall(block)
            except (EOFError, ConnectionError):
                pass
    assert not drops and not pauses and count >= 4, (count, drops, pauses)
    if drain_cut:
        assert count >= 5 and cut_bytes >= 48_000, (count, cut_bytes)
    if outage == "--late":
        assert count >= 6, "Expected a late A/V connection followed by audio-only recovery"


def report(path):
    info = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-show_entries", "stream=codec_name,channels,sample_rate,bit_rate,duration,time_base",
        "-of", "json", path], timeout=20))["streams"]
    audio = next(s for s in info if s["codec_name"] == "aac")
    assert (audio["channels"], audio["sample_rate"], audio["time_base"]) == (2, "48000", "1/48000")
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


def memory_sample(*processes):
    # Keep the samples with this set only. PID order avoids confusing
    # identically named primary and spare servers.
    rows = subprocess.check_output(["ps", "-o", "pid=,rss=", "-p",
        ",".join(str(proc.pid) for proc in processes)], text=True, timeout=5)
    rss = dict(tuple(map(int, row.split())) for row in rows.splitlines() if row.strip())
    return tuple(rss[proc.pid] for proc in processes)


def rss_quarters(sizes):
    # Each reading is 30 s apart. Separate start-up from the steady
    # state and keep only the medians of four non-overlapping intervals.
    # This is a trend diagnostic, never a substitute for a queue limit.
    if len(sizes) < 12:
        return None
    from statistics import median
    n = len(sizes)
    return [int(median(sizes[i*n//4:(i+1)*n//4])) for i in range(4)]


def verify_clock(take, frames, faults):
    header, *events, summary = [json.loads(line) for line in (take / "Clock-check.jsonl").read_bytes().splitlines()]
    assert header["scope"] == "mac-master-pcm-clock" and header["sample_rate"] == 48000
    assert summary["kind"] == "finish" and summary["clean_close"]
    assert summary["actual_frames"] == summary["total_frames"] == frames
    assert summary["events_logged"] == len(events) and not summary["events_dropped"]
    if faults:
        assert summary["quality"] == "check_timing"
        assert summary["gap_frames"] == summary["overlap_frames"] == 4801
        assert summary["invalid_pts_frames"] == 3200
        assert [(e["kind"], e["wav_frame"], e.get("delta_frames")) for e in events] == [
            ("discontinuity", 80000, 1), ("discontinuity", 81600, 4800),
            ("discontinuity", 88000, -4801), ("invalid_pts", 91200, None),
            ("pts_resumed", 94400, 0),
        ], events
    else:
        assert summary["quality"] == "clean" and not events
    print(f'Clock {summary["quality"]}, {frames} actual frames and {len(events)} events', flush=True)


def verify_movie(root, recording, wav):
    verifier = root / "movie-alignment"
    subprocess.run(["cc", "-O2", "-Wall", "-Werror", Path(__file__).with_name("check-movie-audio.c"),
                    "-lm", "-o", verifier], check=True, timeout=30)
    with subprocess.Popen(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-i", recording,
                           "-vn", "-f", "f32le", "-"], stdout=subprocess.PIPE) as decoder:
        try:
            subprocess.run([verifier, *wav], stdin=decoder.stdout, check=True, timeout=600)
            assert decoder.wait(timeout=10) == 0
        finally:
            stop(decoder)


def verify_stems(wav, frames):
    # This fixture routes each unmodified input to the corresponding
    # programme channel. Verify all three bytes even across file rolls.
    for side in range(2):
        parts = sorted((wav[0].parent / f"Dry channel {side + 1:02}").glob("Audio-*.wav"))
        assert [p.name for p in parts] == [p.name for p in wav], (
            "dry channel roll", side + 1, [p.name for p in parts], [p.name for p in wav])
        for dry, mixed, length in zip(parts, wav, frames, strict=True):
            with dry.open("rb") as stem, mixed.open("rb") as master:
                header = stem.read(60)
                assert header[:4] == b"RIFF" and header[22] == 1 and header[34] == 24
                assert int.from_bytes(header[56:60], "little") == length * 3, (
                    side + 1, dry.name, int.from_bytes(header[56:60], "little"), length * 3)
                master.seek(60)
                for start in range(0, length, 48000):
                    n = min(length - start, 48000)
                    raw, pcm = stem.read(3 * n), master.read(6 * n)
                    assert len(raw) == 3 * n and len(pcm) == 6 * n
                    for byte in range(3):
                        assert raw[byte::3] == pcm[3 * side + byte::6], (side, dry.name, start, byte)
                assert not (stem.read(1) or master.read(1))
    print(f"Verified both dry inputs against all {sum(frames)} programme frames", flush=True)


def verify_master(take, verify, client, duration):
    wav = sorted(take.glob("Audio-*.wav"))
    frames = [(p.stat().st_size - 60) // 6 for p in wav]
    print("WAV frames per file", frames, flush=True)
    assert wav, "No generated programme WAV"
    # A failed run may still have a clean prefix. Check every saved sample
    # against the generator before the temporary files are removed.
    subprocess.run([verify, *wav], check=True, timeout=120, env=client)
    verify_clock(take, sum(frames), "STUDIO_TEST_CLOCK_FAULT" in client)
    if "STUDIO_TEST_DESK" in client:
        verify_stems(wav, frames)
    required = duration * 48000
    assert sum(frames) >= required, f"Short WAV by {required - sum(frames)} stereo frames"
    assert all(n == 86400000 for n in frames[:-1]), frames
    return wav, frames


def run(exe, server, duration, root, outage=False, audience=None):
    assert (55 if outage else 40) <= duration <= 43200
    assert shutil.disk_usage(root).free > (duration * 3_000_000 + (2 << 30))
    http, rtmp = port(), port()
    password = secrets.token_hex(16)
    context = tls["certificates"](root, False)
    verify = root / "verify-gig"
    subprocess.run(["cc", "-O2", "-Wall", "-Werror", Path(__file__).with_suffix(".c"), "-o", verify],
                   check=True, timeout=30)
    if "STUDIO_TEST_SEPARATE_SYNC" in os.environ:
        assert "STUDIO_TEST_MUSIC" in os.environ
        subprocess.run([verify, "--calibrate"], check=True, timeout=15)
    grace = 12 if outage == "--retained" else 4
    settings = dict(SAPFLOW_HTTP_ADDR=f"{host}:{http}", SAPFLOW_HTTP_THREADS="2",
                    SAPFLOW_RTMP_ADDR=f"{host}:{rtmp}", SAPFLOW_SRT_ADDR=f"{host}:{port(socket.SOCK_DGRAM)}",
                    SAPFLOW_RECORDINGS=str(root / "recordings"), SAPFLOW_RECONNECT_GRACE=str(grace),
                    SAPFLOW_PUBLISH_USER="studio", SAPFLOW_PUBLISH_PASS=password)
    trace = root / "encoded.log"
    audit = "STUDIO_AUDIT_AAC" in os.environ
    with ExitStack() as scope, trace.open("wb") as diagnostics, socket.socket() as sock, (root/"server.log").open("wb") as log:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 32768)
        sock.bind((host, 0))
        sock.listen(3)
        client = dict(os.environ, STUDIO_CHECK_KEY="event-studio?user=studio&pass="+password,
                      STUDIO_VIEWER_PORT=str(http), STUDIO_CHECK_PORT=str(sock.getsockname()[1]), SSL_CERT_FILE=str(root/"ca.pem"),
                      STUDIO_STRESS_PATTERN="1", STUDIO_TEST_ENCODER="1")
        if audit:
            srt, secondary_http = port(socket.SOCK_DGRAM), port()
            secret = secrets.token_hex(24)
            secondary = subprocess.Popen([server], cwd=root, stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL, env=dict(SAPFLOW_OPEN_PUBLISH="1",
                SAPFLOW_HTTP_ADDR=f"{host}:{secondary_http}", SAPFLOW_HTTP_THREADS="2",
                SAPFLOW_RTMP_ADDR="off", SAPFLOW_SRT_ADDR=f"{host}:{srt}",
                SAPFLOW_SRT_PASSPHRASE=secret, SAPFLOW_SRT_ENCRYPTION="required",
                **({"SAPFLOW_TS_CONCERT_AUDIO": "1"} if "STUDIO_TEST_TS_CONCERT" in client else {}),
                SAPFLOW_RECONNECT_GRACE="1", SAPFLOW_RECORDINGS=str(root / "spare")))
            scope.callback(stop, secondary)
            def spare_ready():
                assert secondary.poll() is None
                with socket.create_connection((host, secondary_http), timeout=.3):
                    return True
            stream["wait_for"](spare_ready)
            client.update(STUDIO_TEST_SECONDARY_PORT=str(srt),
                          STUDIO_TEST_SECONDARY_PASSPHRASE=secret)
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
                memory = []
                next_sample = 30
                next_report = 300
                bursts = [15 + lead + (12 if outage else 0)] + ([duration//2-3, duration-67] if duration >= 600 else [])
                try:
                    extra = []
                    if "STUDIO_TEST_DESK" in client:
                        assert audit and "STUDIO_CHECK_BACKUP" in client and 75 <= duration <= 7200
                        client["STUDIO_TEST_TITLE"] = "1"
                        extra = ["--desk-check", "--stems"]
                    publisher = subprocess.Popen([exe, root, "--secure", "--gig", f"--seconds={duration}", *extra], env=client,
                                                 stderr=diagnostics if audit else None)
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
                            if audit:
                                assert secondary.poll() is None
                                if now-start >= next_sample:
                                    memory.append(memory_sample(publisher, receiver, secondary))
                                    next_sample += 30
                            if now-start >= next_report:
                                assert shutil.disk_usage(root).free > 2 << 30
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
                        if audit and publisher.returncode:
                            with trace.open("rb") as log:
                                log.seek(max(0, trace.stat().st_size - 4096))
                                for line in log:
                                    if not line.startswith(b"SFAAC "):
                                        print(line.decode(errors="replace").replace(password, "<redacted>"))
                            print(f"Publisher exited {publisher.returncode}")
                finally:
                    done.set()
                print(f"Elapsed {time.monotonic()-start:.2f}s, longest observed interval between fresh segments {gap:.2f}s", flush=True)
                fault_result = work.exception()
                if fault_result:
                    print(f"Fault schedule incomplete: {fault_result!r}", flush=True)
                if memory:
                    for label, sizes in zip(("Studio", "Sapflow", "Spare"), zip(*memory)):
                        print(f"{label} RSS KiB, {len(sizes)} readings, "
                              f"first {sizes[0]}, max {max(sizes)}, last {sizes[-1]}, "
                              f"quarter medians {rss_quarters(sizes)}", flush=True)
                if audience:
                    audience.finish()
            time.sleep(grace + 1)
            [take] = root.glob("Video test *")
            wav, frames = verify_master(take, verify, client, duration)
            movie_path = take / ("Video-001.mp4" if (take / "Video-001.mp4").exists() else "Video.mp4")
            print("Local movie", report(movie_path), flush=True)
            if audit:
                verify_movie(root, movie_path, wav)
            if "STUDIO_TEST_DESK" in client:
                # Decode the actual programme on both sides of the card.
                levels = []
                for at in [23, 25, 28]:
                    grey = subprocess.check_output([
                        "ffmpeg", "-v", "error", "-xerror", "-nostdin", "-ss", str(at),
                        "-i", movie_path, "-an", "-frames:v", "1", "-vf", "scale=1:1,format=gray",
                        "-f", "rawvideo", "-"], timeout=15)
                    assert len(grey) == 1
                    levels.append(grey[0])
                print("Decoded before, on and after the card", levels, flush=True)
                assert levels[0] < 210 < levels[1] and levels[2] < 210
            recordings = sorted(root.glob("recordings/live/event-studio/*.mp4"))
            if audit:
                verify_packets = runpy.run_path(str(Path(__file__).with_name("check-packets.py")))["verify"]
                [spare] = (root / "spare/live/event-backup").glob("*.mp4")
                print("Independent encrypted backup", report(spare), flush=True)
                # Record encoder-to-receiver completeness independently
                # of the spectral audit, even if one pilot later fails.
                verify_packets(trace, [spare], sum(frames))
                verify_packets(trace, recordings, sum(frames))
                check_pilots(verify, spare)
            received = 0
            parts = []
            for path in recordings:
                info = report(path)
                print("Receiver", info, flush=True)
                assert int(next(s["bit_rate"] for s in info if s["codec_name"] == "aac")) > 280000
                count = subprocess.check_output(["ffprobe", "-v", "error", "-select_streams", "a",
                    "-count_packets", "-show_entries", "stream=nb_read_packets", "-of", "csv=p=0", path],
                    timeout=120)
                parts.append((path, int(count)))
                received += int(count) * 1024
                check_pilots(verify, path)
            print(f"Received {received} AAC frames per channel, raw length minus WAV {received-sum(frames):+d} frames including priming and padding", flush=True)
            delivery = json.loads((take / "Stream-check.json").read_bytes())
            print("Primary across all faults", delivery, flush=True)
            if audit:
                runpy.run_path(str(Path(__file__).with_name("check-packets.py")))["verify_receipt"](
                    trace, sum(frames), delivery)
                if "STUDIO_TEST_PICTURE_CLOCK" in client:
                    runpy.run_path(str(Path(__file__).with_name("check-picture-clock.py")))["verify"](
                        movie_path, parts, sum(frames), delivery["encoded_audio"], "STUDIO_TEST_DESK" in client)
            assert delivery["sender_finished_normally"]
            assert delivery["expired_units"] == delivery["outside_tail_units"] == 0
            if outage == "--retained":
                assert delivery["reconciled_handoffs"] > 0 and delivery["unverified_handoffs"] == 0
            if "STUDIO_TEST_RESTORE_COOLDOWN" in client:
                assert audit and delivery["reconnections"] >= 9
                with trace.open("rb") as lines:
                    waits = [line for line in lines if b"Waiting " in line and b"to restore picture" in line]
                assert waits, "fourth switch never exercised the cooldown"
            work.result()
            assert publisher.returncode == 0
            assert 1 in seen.values() and list(seen.values())[-1] == 2
            assert updated-start > duration-5
            tolerance = 5 if duration >= 600 else .25
            assert abs(sum(frames)-received) < tolerance * 48000
            assert recordings and password.encode() not in (take/"Cues.jsonl").read_bytes()
        finally:
            done.set()
            for job in pressure:
                stop(job)
            stop(receiver)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O so validation remains enabled")
    if len(sys.argv) not in (4, 5) or sys.argv[4:] not in ([], ["--outage"], ["--blackout"], ["--retained"], ["--slow"], ["--late"]):
        sys.exit("Usage: check-gig.py MOVIE_CHECK SAPFLOW SECONDS [--outage|--blackout|--retained|--slow|--late]")
    with tempfile.TemporaryDirectory(prefix="studio-gig-") as scratch:
        run(*(str(Path(s).resolve()) for s in sys.argv[1:3]), int(sys.argv[3]), Path(scratch), sys.argv[4] if len(sys.argv) == 5 else None)
