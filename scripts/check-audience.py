"""Exercise a real browser player through the generated Mac gig rehearsal."""
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tempfile
import threading
import time

gig = runpy.run_path(str(Path(__file__).with_name("check-gig.py")))
host = gig["host"]
base = gig["base"]


def handler(http, assets, readings):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def send(self, status, mime, body):
            self.send_response(status)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Security-Policy",
                             "default-src 'self'; media-src 'self' blob:; worker-src 'self' blob:")
            self.end_headers()
            try:
                self.wfile.write(body)
            except ConnectionError:
                pass

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            if self.path != "/reading" or not 0 < length <= 65536:
                self.send_error(400)
                return
            readings.extend(json.loads(self.rfile.read(length)))
            self.send(204, "text/plain", b"")

        def do_GET(self):
            if self.path in assets:
                self.send(200, *assets[self.path])
                return
            if not re.fullmatch(base + r"(?:index\.m3u8|stream\.m3u8|[a-f0-9]+_(?:init|part|seg)\d*\.mp4)(?:\?[\w&=.-]+)?", self.path):
                self.send_error(404)
                return
            # One origin for the player, audio graph and Sapflow. Forward the
            # player's own playlist queries, including blocking part reloads.
            conn = HTTPConnection(host, http, timeout=8)
            try:
                conn.request("GET", self.path)
                response = conn.getresponse()
                self.send(response.status, response.getheader("Content-Type", "application/octet-stream"),
                          response.read(8 << 20))
            except OSError:
                self.send_error(502)
            finally:
                conn.close()
    return Handler


class Audience:
    def __init__(self, root, chrome, player):
        self.root, self.chrome = root, chrome
        self.readings = []
        self.browser = self.server = None
        self.assets = {
            "/": ("text/html", b'<!doctype html><div id="player"></div>'
                  b'<script type="module" src="/listen.js"></script>'),
            "/player.js": ("text/javascript", player.read_bytes()),
            "/meter.js": ("text/javascript", Path(__file__).with_name("audience-worklet.js").read_bytes()),
            "/listen.js": ("text/javascript", Path(__file__).with_name("audience.js").read_bytes()),
        }

    def observe(self, http, start):
        if self.browser:
            assert self.browser.poll() is None, "Browser exited before the end"
            return
        self.origin_ms = (time.time() - (time.monotonic() - start)) * 1000
        self.server = ThreadingHTTPServer((host, 0), handler(http, self.assets, self.readings))
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        url = f"http://{host}:{self.server.server_port}/"
        with (self.root / "chrome.log").open("wb") as log:
            self.browser = subprocess.Popen([
                self.chrome, "--headless=new", "--no-first-run", "--no-default-browser-check",
                "--disable-background-networking", "--disable-sync", "--mute-audio",
                "--autoplay-policy=no-user-gesture-required", "--window-size=1280,800",
                "--user-data-dir=" + str(self.root / "browser"), url
            ], stdout=log, stderr=log)

    def finish(self):
        if self.browser:
            gig["stop"](self.browser)
            self.browser = None
        if self.server:
            self.server.shutdown()
            self.server.server_close()
            self.thread.join()
            self.server = None

    def verify(self, outage):
        samples = []
        for ms, kind, *data in sorted(self.readings, key=lambda r: r[0]):
            t = (ms - self.origin_ms) / 1000
            if kind == "pcm":
                samples.append((t, *data))
            else:
                print(f"Player {t:.2f}s {kind}", *data)
        assert samples, "No Web Audio measurements"
        stereo = [s for s in samples if s[1] == 3]
        print("Player stereo windows", len(stereo), "out of", len(samples))
        print("Player left-only and right-only windows", *(sum(s[1] == side for s in samples) for side in (1, 2)))
        # A boundary can split one pilot window. Three consecutive
        # single-channel readings indicate sustained imbalance or loss.
        one_side = 0
        for sample in samples:
            one_side = one_side + 1 if sample[1] in (1, 2) else 0
            assert one_side < 3, f"Only one pilot audible through {sample[0]:.2f}s"
        assert stereo, "No stereo from the player"
        print(f"Player stereo from {stereo[0][0]:.2f}s to {stereo[-1][0]:.2f}s")
        gaps = [(a[0], b[0]) for a, b in zip(stereo, stereo[1:]) if b[0]-a[0] > .2]
        for a, b in gaps[:12]:
            print(f"Interval between stereo samples {a:.2f} to {b:.2f}s ({b-a:.2f}s)")
        shift = 12 if outage else 0
        markers = {i: sum(s[3] == i for s in stereo) for i in range(10, 59 if outage else 53)}
        print("Player stereo windows per source second from 10", list(markers.values()))
        for i in ((15, 22, 33, 43, 53) if outage else (15, 26, 27, 39)):
            times = [round(s[0], 2) for s in stereo if s[3] == i]
            print(f"Player source second {i} heard at", times[:1], times[-1:])
        phases = [(7, 14), (24, 28), (32 + shift, 38 + shift), (48 + shift, 59 + shift)]
        for a, b in phases:
            group = [s for s in samples if a <= s[0] < b]
            frames = (group[-1][2] - group[0][2]) if group else 0
            print(f"Player {a}-{b}s: {sum(s[1] == 3 for s in group)}/{len(group)} stereo, {frames} frames")
        assert stereo[0][0] < 12 and stereo[-1][0] > 58 + shift, "No stereo at startup or at the end"
        before = [s for s in stereo if 7 <= s[0] < 14]
        assert len(before) >= 110 and before[-1][2] - before[0][2] >= 60, "No steady picture and stereo before the cut"
        # A blackout interrupts transmission itself. Once it ends, the
        # player should resume with the saved music, at the original speed.
        for a, b in gaps:
            if outage and 14 <= a < 24:
                # Rejecting four attempts used to cost nearly eight seconds
                # of retry waits. A timed blackout is a different workload.
                limit = 3.5 if outage == "--outage" else 8
                assert b <= 27 and b-a <= limit, "Playback failed to recover from the extended outage"
            elif outage:
                assert b-a < .5, "Playback stalled again after recovery"
            elif b > 32 + shift:
                assert b-a < .5, "Stereo interrupted during music or picture restoration"
            else:
                assert b-a <= 3.5, "Playback stalled outside the extended outage"
        assert all(15 <= n <= 22 for n in markers.values()), "Missing or repeated source passage"
        seconds = [s[3] for s in stereo if s[3] in markers]
        assert seconds == sorted(seconds), "Source seconds played out of order"
        if not outage:
            # Every time through a quick reconnect the picture should
            # come back without the fixture requesting a manual restore.
            resumed = [s for s in stereo if 16 <= s[3] < 21]
            assert resumed[-1][2] - resumed[0][2] >= 60, "Quick reconnect lost the picture"
            assert not any(12 <= a < 24 for a, _ in gaps), "Quick reconnect stalled the music"
        else:
            for i in (15, 33, 43, 53):
                phase = [s for s in stereo if i <= s[3] < i + 5]
                motion = phase[-1][2] - phase[0][2]
                if i in (15, 43):
                    assert motion == 0, f"Expected audio only at source second {i}"
                else:
                    assert motion >= 60, f"Expected restored video at source second {i}"
        # Recovery can leave playback further behind the live edge. Use
        # the tones to identify the source passage, independently of latency.
        music = [s for s in stereo if 30 + shift <= s[3] < 36 + shift]
        assert len(music) >= 100, "No sustained stereo in the audio-only section"
        assert music[-1][2] == music[0][2], "Picture still advancing during audio-only playback"
        end = [s for s in stereo if 42 + shift <= s[3]]
        assert len(end) >= (100 if outage else 180) and end[-1][2] - end[0][2] >= 60, "Picture or stereo failed to recover"


if __name__ == "__main__":
    if len(sys.argv) not in (5, 6) or sys.argv[5:] not in ([], ["--outage"], ["--blackout"], ["--retained"], ["--slow"], ["--late"]):
        sys.exit("Usage: check-audience.py MOVIE_CHECK SAPFLOW CHROME PLAYER_JS [--outage|--blackout|--retained|--slow|--late]")
    outage = sys.argv[5] if len(sys.argv) == 6 else None
    duration = 72 if outage else 60
    exe, receiver, chrome, player = [Path(s).resolve(strict=True) for s in sys.argv[1:5]]
    with tempfile.TemporaryDirectory(prefix="studio-player-") as scratch:
        audience = Audience(Path(scratch), chrome, player)
        try:
            gig["run"](exe, receiver, duration, Path(scratch), outage, audience)
        finally:
            audience.finish()
        audience.verify(outage)
