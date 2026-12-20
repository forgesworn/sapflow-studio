"""Read the 30 Hz source counter from decoded pixels on the 48 kHz AAC clock."""
import json
from pathlib import Path
import subprocess
import tempfile


def counter(line, allow_card):
    assert len(line) == 40, "short picture marker"
    if allow_card and min(line) > 200:
        return None
    result = 0
    for bit in range(20):
        light, dark = line[2 * bit:2 * bit + 2]
        assert abs(light - dark) >= 125, ("damaged marker", bit, light, dark)
        result |= (light > dark) << bit
    return result


def pictures(recording, limit):
    # Decode only generated fixtures. Preserve the source clock, including
    # VFR holes. No filter-generated duplicates and no raw frames retained.
    with tempfile.TemporaryDirectory(prefix="picture-counter-") as tmp:
        pts = Path(tmp) / "time"
        raw = Path(tmp) / "marker"
        subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-xerror", "-copyts", "-threads", "3",
                        "-i", recording, "-map", "0:v:0", "-an", "-sn",
                        "-vf", "crop=iw:ih/20:0:ih/10,scale=40:1:flags=area,format=gray",
                        "-frames:v", str(limit + 1), "-fps_mode", "passthrough",
                        "-enc_time_base", "1:48000", "-stats_mux_pre", pts, "-stats_mux_pre_fmt", "{pts}",
                        "-threads", "1", "-c:v", "rawvideo", "-f", "rawvideo", raw], check=True, timeout=1200)
        with raw.open("rb") as pixels, pts.open() as times:
            for i, line in enumerate(times):
                assert i < limit, "extra pictures"
                yield int(line), pixels.read(40)
            assert not pixels.read(1)


class Measurement:
    def __init__(self, frames, desk):
        self.limit, rem = divmod(frames, 1600)
        assert self.limit < 1 << 20 and rem == 0
        self.desk = desk
        self.previous = -1
        self.parts = 0
        # Measure each return on the source clock. A fast reconnect can
        # continue inside the same MP4. Require at least one second of
        # moving pictures in each distinct post-fault window.
        duration = self.limit // 30
        windows = [(0, 4), (27, 29), (40, 46), (57, 74)]
        if duration >= 600:
            windows += [(duration // 2 + 2, duration // 2 + 22),
                        (duration - 88, duration - 67), (duration - 50, duration - 1)]
        self.returns = {(start, end): 0 for start, end in windows}
        self.cards = self.count = self.gaps = self.injected = self.longest = 0
        self.minimum = self.maximum = None

    def add(self, rows, audio_offset):
        last = None
        for pts, line in rows:
            assert last is None or pts > last, ("non-increasing picture clock", pts, last)
            last = pts
            when = audio_offset + pts
            index = counter(line, self.desk)
            if index is None:
                assert 24 * 48000 <= when <= 27 * 48000, ("unexpected card", when)
                self.cards += 1
            else:
                assert self.previous < index < self.limit, ("repeated, reversed or extra picture", self.previous, index)
                self.injected += int(72 <= index < 78)
                skipped = index - self.previous - 1
                if skipped:
                    self.gaps += 1
                    self.longest = max(self.longest, skipped)
                self.previous = index
                if self.desk:
                    for start, end in self.returns:
                        if start * 30 <= index < end * 30:
                            self.returns[start, end] += 1
                delta = when - 1600 * index
                self.minimum = delta if self.minimum is None else min(self.minimum, delta)
                self.maximum = delta if self.maximum is None else max(self.maximum, delta)
            self.count += 1
        assert last is not None, "empty picture track"
        self.parts += 1

    def check_restoration(self):
        # A 75+ second desk run loses its uplink, stalls the new socket
        # and interrupts the encoder. Each must return to moving pictures.
        # Long sets add another two outages and another stalled socket.
        long_set = self.limit >= 600 * 30
        print("Moving pictures by recovery window", self.returns, flush=True)
        assert self.parts >= (5 if long_set else 4), ("missing picture track after audio-only", self.parts)
        for window, count in self.returns.items():
            assert count >= 30, ("missing restored video", window, count)
        assert self.cards, "no received camera holding card"
        assert self.limit - self.previous - 1 < 30, "moving pictures missing at the end"
        # Budget 25 seconds per blackout (10 s offline plus the 9 s
        # confidence wait and fresh IDR) and 15 s per other disruption.
        budget = (25 + 2 * 15) + (2 * 25 + 15 if long_set else 0)
        assert self.limit - self.count <= budget * 30, "excessive missing pictures"
        assert self.longest <= 25 * 30, "picture recovery took over 25 seconds"

    def check_keys(self, keys):
        # The first return after the long outage can start on the white
        # camera card. The later two quick cuts happen within a file.
        duration = self.limit // 30
        windows = [(0, 2), (18, 28), (37, 45), (54, 62)]
        if duration >= 600:
            windows += [(duration // 2 - 2, duration // 2 + 4),
                        (duration - 92, duration - 86), (duration - 56, duration - 49)]
        for start, end in windows:
            assert any(start * 48000 <= key < end * 48000 for key in keys), (
                "no usable keyframe on return", start, end)

    def finish(self, local):
        assert self.minimum is not None and self.count <= self.limit
        tail = self.limit - self.previous - 1
        missing = self.limit - self.count
        print("Picture clock", "local" if local else "receiver", self.count, "of", self.limit,
              "pictures in", self.parts, "parts,", self.cards, "cards,", missing, "omissions,", self.gaps, "breaks, longest span without counter",
              max(self.longest, tail), "pictures, offset", self.minimum, "to", self.maximum, "samples", flush=True)
        if local:
            assert self.cards >= 60 if self.desk else not self.cards
            assert self.minimum == self.maximum == 0, "local picture moved on the source clock"
            assert missing == 6 and self.injected == 0, "expected only the six injected local encoder stalls"
        else:
            if self.desk:
                self.check_restoration()
            assert max(abs(self.minimum), abs(self.maximum)) <= 96, "receiver picture differs from sound by over 2 ms"


def verify(movie, parts, frames, seal, desk):
    # A local omission must fail the rehearsal. Still measure all received
    # pictures before the temporary take is removed, even on that failure.
    try:
        master = Measurement(frames, desk)
        master.add(pictures(movie, master.limit), 0)
        master.finish(True)
    finally:
        verify_receiver(parts, frames, seal, desk)


def verify_receiver(parts, frames, seal, desk):
    delivered = Measurement(frames, desk)
    # Whole access units, including the leading codec samples. The caller
    # independently verified their order and contents against the encoder.
    offset = -seal["leading_frames"]
    keys = []
    for path, count in parts:
        streams = json.loads(subprocess.check_output([
            "ffprobe", "-v", "error", "-show_entries", "stream=codec_type,time_base,start_pts",
            "-of", "json", path], timeout=20))["streams"]
        [sound] = [s for s in streams if s["codec_type"] == "audio"]
        assert sound["time_base"] == "1/48000"
        if any(s["codec_type"] == "video" for s in streams):
            origin = offset - int(sound["start_pts"])
            if desk:
                # Ask the decoder for independently decodable pictures.
                # Keep only the presentation instants, never the media.
                [video] = [s for s in streams if s["codec_type"] == "video"]
                assert video["time_base"] == "1/90000"
                points = subprocess.check_output([
                    "ffprobe", "-v", "error", "-threads", "2", "-skip_frame", "nokey",
                    "-select_streams", "v:0", "-show_frames", "-show_entries", "frame=pts,key_frame",
                    "-of", "csv=p=0", path], timeout=360).splitlines()
                stamps = [origin + round(int(row.split(b",")[1]) * 8 / 15)
                          for row in points if row.startswith(b"1,")]
                assert stamps, "receiver track has no decodable keyframe"
                keys.extend(stamps)
            delivered.add(pictures(path, delivered.limit), origin)
        offset += count * 1024
    assert offset == frames + seal["trailing_frames"]
    delivered.finish(False)
    if desk:
        delivered.check_keys(keys)
