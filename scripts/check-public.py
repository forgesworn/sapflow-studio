"""Check the actual Studio, Sapflow, warm V4V standby and browser together.

Only generated media. Supply a same-revision bundle from V4V's
node scripts/rehearse-concert.mjs --bundle, and a local image if needed.
"""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import http.server
import json
import os
import queue
from pathlib import Path
import runpy
import secrets
import select
import socket
import subprocess
import sys
import tempfile
import threading
import time


def script(name):
    return runpy.run_path(str(Path(__file__).with_name(name)))


gig = script("check-gig.py")
host, tls, port, stop = (gig[name] for name in ("host", "tls", "port", "stop"))


def proxy(sock, context, rtmp, done):
    sock.settimeout(.5)
    connections = 0
    stall = time.monotonic() + 103
    while not done.is_set():
        try:
            with tls["accept"](sock, context) as peer, socket.create_connection((host, rtmp), timeout=3) as source:
                connections += 1
                while not done.is_set():
                    # A second independent uplink stall after restoring
                    # the primary picture must not disturb the chosen spare.
                    if stall and time.monotonic() >= stall:
                        stall = None
                        done.wait(2.45)
                    ready = [peer] if peer.pending() else select.select([peer, source], [], [], .5)[0]
                    for stream in ready:
                        block = stream.recv(65536)
                        if not block:
                            raise EOFError
                        (source if stream is peer else peer).sendall(block)
        except (EOFError, TimeoutError, ConnectionError):
            continue
    assert connections >= 4 and stall is None


class Events(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        self.connection.settimeout(2)
        size = int(self.headers.get("Content-Length", 0))
        if self.path != self.server.hook or not 0 < size <= 65536:
            self.send_error(400)
            return
        body = json.loads(self.rfile.read(size))
        if body.get("event") == "recordSegmentComplete":
            self.server.events.put_nowait(body)
        self.send_response(204)
        self.end_headers()


def watch(scope):
    listener = scope.enter_context(http.server.HTTPServer((host, 0), Events))
    listener.hook = "/recording/" + secrets.token_hex(16)
    listener.events = queue.Queue(maxsize=32)
    thread = threading.Thread(target=listener.serve_forever, daemon=True)
    thread.start()
    scope.callback(thread.join, 4)
    scope.callback(listener.shutdown)
    return listener


def verify_crash(packets, trace, frames, files, interrupted, spare, report, killed):
    # This bounded fixture has one forced death. Require two exact ends,
    # one identified missing range, and a completely verified second copy.
    source = list(packets["encoded"](trace, frames))
    hashes = [digest for _, digest in source]
    first = list(packets["hashes"](interrupted))
    rest = [digest for path in files if path != interrupted for digest in packets["hashes"](path)]
    assert first and rest and first == hashes[:len(first)] and rest == hashes[-len(rest):]
    end = len(source) - len(rest)
    assert 0 < end - len(first) < 96 and abs(source[len(first)][0] / 48000 - killed) < 2
    assert report["unverified_handoffs"] == 1
    assert not report["expired_units"] and not report["outside_tail_units"]
    replacement = list(packets["hashes"](spare))[len(first):end]
    assert first + replacement + rest == hashes
    print(f"Forced server shutdown. Primary missing frames [{source[len(first)][0]}, {source[end][0]}). "
          f"All {len(replacement)} corresponding AAC units independently verified in the spare. "
          "Original retained as incomplete.", flush=True)


def recover_copy(viewer, take, files, spare, frames, source, root):
    # Verify on the actual V4V editing path. Move only the missing region
    # and reopen the assembled private file with an independent demuxer.
    tool = viewer / "scripts/recover-studio-audio.mjs"
    def command(action, *args):
        return json.loads(subprocess.check_output(
            ["node", tool, action, take / "Stream-check.json", *args], timeout=90))

    order = [*files[0], "--after", *files[1]]
    plan = command("plan", *order)
    assert not plan["verified"] and plan["clock"]["frames"] == frames
    window = plan["window"]
    patch, copy = root / "missing.m4a", root / "recovered.m4a"
    proof = command("pack", spare, str(window["from"]), str(window["until"]), window["confirmation"], patch)
    assert proof["units"] == window["until"] - window["from"]
    assert patch.stat().st_size < spare.stat().st_size
    proof = command("assemble", patch, window["confirmation"], copy, *order)
    assert proof["requiresReview"] and proof["encoded"] == plan["clock"]["digest"]
    assert proof["decoded"]["stereoFrames"] == proof["units"] * 1024
    assert proof["decoded"]["programmeFrames"] == frames
    packets = script("check-packets.py")
    packets["verify"](source, [copy], frames)
    print(f'Recovered private AAC using {patch.stat().st_size} of {spare.stat().st_size} spare bytes, '
          f'master range [{window["firstFrame"]}, {window["endFrame"]}), all {proof["units"]} units match', flush=True)


def run(root, exe, server, viewer, bundle):
    verifier = root / "verify"
    subprocess.run(["cc", "-O2", "-Wall", "-Werror", Path(__file__).with_name("check-gig.c"), "-o", verifier],
                   check=True, timeout=30)
    context = tls["certificates"](root, False)
    main, spare, rtmp = port(), port(), port()
    srt, secret = port(socket.SOCK_DGRAM), secrets.token_hex(24)
    password = secrets.token_hex(16)
    done = threading.Event()
    trace = root / "encoded.log"
    with ExitStack() as scope:
        def start(http, name, **settings):
            proc = subprocess.Popen([server], cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                env=dict(SAPFLOW_HTTP_ADDR=f"{host}:{http}", SAPFLOW_HTTP_THREADS="2",
                         SAPFLOW_RECONNECT_GRACE="1", SAPFLOW_RECORDINGS=str(root/name), **settings))
            scope.callback(stop, proc)

            def ready():
                assert proc.poll() is None
                with socket.create_connection((host, http), timeout=.3):
                    return True
            gig["stream"]["wait_for"](ready)
            return proc

        crash = os.environ.get("STUDIO_TEST_ORIGIN_KILL") == "1"
        events = watch(scope)
        def primary(name):
            return start(main, "before" if crash else name,
                         SAPFLOW_CALLBACK_URL=f"http://{host}:{events.server_port}{events.hook}",
                         SAPFLOW_RTMP_ADDR=f"{host}:{rtmp}",
                         SAPFLOW_SRT_ADDR=f"{host}:{port(socket.SOCK_DGRAM)}",
                         SAPFLOW_PUBLISH_USER="studio", SAPFLOW_PUBLISH_PASS=password)

        receiver = primary("before")
        backup = start(spare, "spare", SAPFLOW_RTMP_ADDR="off", SAPFLOW_OPEN_PUBLISH="1",
                       SAPFLOW_SRT_ADDR=f"{host}:{srt}", SAPFLOW_SRT_PASSPHRASE=secret,
                       SAPFLOW_SRT_ENCRYPTION="required")
        sock = scope.enter_context(socket.socket())
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 32768)
        sock.bind((host, 0))
        sock.listen(4)
        pool = scope.enter_context(ThreadPoolExecutor(max_workers=1))
        work = pool.submit(proxy, sock, context, rtmp, done)
        scope.callback(done.set)
        client = dict(os.environ, STUDIO_CHECK_KEY="event-studio?user=studio&pass="+password,
                      STUDIO_VIEWER_PORT=str(main), STUDIO_CHECK_PORT=str(sock.getsockname()[1]),
                      SSL_CERT_FILE=str(root/"ca.pem"), STUDIO_AUDIT_AAC="1", STUDIO_STRESS_PATTERN="1",
                      STUDIO_TEST_SECONDARY_PORT=str(srt), STUDIO_TEST_SECONDARY_PASSPHRASE=secret,
                      STUDIO_TEST_MARKERS="1", STUDIO_TEST_ENCODER="1")
        client.pop("SSL_CERT_DIR", None)
        duration = 160
        started = time.monotonic()
        publisher = subprocess.Popen([exe, root, "--secure", "--gig", f"--seconds={duration}"],
                                     env=client, stderr=scope.enter_context(trace.open("wb")))
        scope.callback(stop, publisher)
        browser = subprocess.Popen(["node", "scripts/rehearse-concert.mjs", "--stdin", "--studio"],
            cwd=viewer, stdin=scope.enter_context(bundle.open("rb")), stdout=subprocess.PIPE, text=True,
            env=dict(os.environ, CONCERT_PRIMARY_PORT=str(main), CONCERT_SPARE_PORT=str(spare)))
        scope.callback(stop, browser)
        restarted = False
        for line in browser.stdout:
            print(line.rstrip(), flush=True)
            if line.strip() == "restart-origin":
                assert not restarted and receiver.poll() is None and backup.poll() is None
                restarted = True
                if crash:
                    killed = time.monotonic() - started
                    receiver.kill()
                    receiver.wait(timeout=5)
                else:
                    stop(receiver)
                time.sleep(8)
                receiver = primary("after")
        assert browser.wait(timeout=10) == 0 and restarted
        result = publisher.wait(timeout=duration + 25)
        done.set()
        work.result()
        if result:
            with trace.open() as log:
                for line in log:
                    if not line.startswith("SFAAC "):
                        print(line.replace(password, "<redacted>").replace(secret, "<redacted>")[:250])
        time.sleep(3)
        assert backup.poll() is None and receiver.poll() is None
        [take] = root.glob("Video test *")
        wav = sorted(take.glob("Audio-*.wav"))
        frames = sum((p.stat().st_size-60)//6 for p in wav)
        assert frames >= duration * 48000
        subprocess.run([verifier, *wav], check=True, timeout=60, env=client)
        [recording] = (root / "spare/live/event-backup").glob("*.mp4")
        gig["check_pilots"](verifier, recording)
        packets = script("check-packets.py")
        packets["verify"](trace, [recording], frames)
        assert result == 0
        files = [sorted((root / name / "live/event-studio").glob("*.mp4")) for name in ("before", "after")]
        report = json.loads((take / "Stream-check.json").read_text())
        print("Primary reconnect report", report, flush=True)
        assert report["scope"] == "primary-aac-reconnect" and report["sender_finished_normally"]
        packets["verify_receipt"](trace, frames, report)
        if crash:
            row = events.events.get(timeout=4)
            assert row["recordingState"] == "incomplete" and row["recordingReason"] == "server-interrupted"
            interrupted = Path(row["segmentPath"])
            assert interrupted in files[0]
            verify_crash(packets, trace, frames, files[0], interrupted, recording, report, killed)
            # Crash recovery deliberately reopens the original storage root.
            # The interruption callback identifies the boundary, not a change of directory.
            before, after = [interrupted], [file for file in files[0] if file != interrupted]
            recover_copy(viewer, take, (before, after), recording, frames, trace, root)
        else:
            assert all(files)
            packets["verify"](trace, files[0]+files[1], frames)
            assert report["reconciled_handoffs"] > 0 and not report["unverified_handoffs"]
            assert not report["expired_units"] and not report["outside_tail_units"]


if __name__ == "__main__":
    if not __debug__ or len(sys.argv) != 5:
        sys.exit("Usage: check-public.py MOVIE_CHECK SAPFLOW V4V BUNDLE")
    with tempfile.TemporaryDirectory(prefix="studio-public-") as scratch:
        run(Path(scratch), *(Path(arg).resolve() for arg in sys.argv[1:]))
