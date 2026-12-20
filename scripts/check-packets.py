"""Compare the generated, pre-transport AAC with both receiver paths."""
from collections import deque
import hashlib
from itertools import islice
import re
from pathlib import Path
import subprocess
import time


def encoded(trace, frames):
    expected = None
    with trace.open() as log:
        for line in log:
            if line.startswith("SFPrime "):
                assert expected is None
                expected = -1024 - int(line.split()[1]) % 1024
                print(f"Leading codec frames {-expected}", flush=True)
            if line.startswith("SFAAC "):
                _, start, digest = line.split()
                assert int(start) == expected and expected < frames
                assert re.fullmatch("[0-9a-f]{64}", digest)
                yield expected, digest
                expected += 1024
    assert expected is not None and 0 <= expected - frames < 1024, (expected, frames)
    print(f"Trailing codec frames {expected - frames}", flush=True)


def check_clock(step, offset, first_fault):
    # A 48 kHz AAC-LC unit spans 1,024 frames. RTMP millisecond rounding
    # permits adjacent steps of 21 or 22 ms. Enforce the same 2 ms bound
    # on cumulative displacement as the independent picture clock.
    assert step <= 32 and offset <= 96, (
        "AAC clock moved from the sample grid", step, offset, first_fault)


def hashes(recording, clocks=None):
    probe = subprocess.Popen(["ffprobe", "-v", "error", "-select_streams", "a",
                              "-show_packets", "-show_entries", "packet=pts,data_hash",
                              "-show_data_hash", "sha256", "-of", "compact=p=0", recording],
                             stdout=subprocess.PIPE, text=True)
    previous = first = first_fault = None
    deviation = jitter = count = 0
    deadline = time.monotonic() + 600
    with probe:
        try:
            for line in probe.stdout:
                fields = dict(field.split("=", 1) for field in line.strip().split("|") if "=" in field)
                assert time.monotonic() < deadline and "pts" in fields, "invalid AAC packet"
                pts = int(fields["pts"])
                if previous is None:
                    first = pts
                else:
                    assert pts > previous, "non-increasing AAC clock"
                    step = pts - previous - 1024
                    offset = pts - first - 1024 * count
                    jitter = max(jitter, abs(step))
                    deviation = max(deviation, abs(offset))
                    if first_fault is None and (abs(step) > 32 or abs(offset) > 96):
                        first_fault = (Path(recording).name, count, step, offset)
                previous = pts
                count += 1
                digest = fields["data_hash"].removeprefix("SHA256:")
                assert re.fullmatch("[0-9a-f]{64}", digest)
                yield digest
            assert probe.wait(timeout=10) == 0 and count
        finally:
            if probe.poll() is None:
                probe.kill()
    print(f"AAC clock {count} packets, maximum step error {jitter} frames, "
          f"maximum offset from first packet {deviation} frames", flush=True)
    if first_fault:
        print("First clock fault (file, packet, step error, offset)", first_fault, flush=True)
    if clocks is None:
        check_clock(jitter, deviation, first_fault)
    else:
        clocks.append((jitter, deviation, first_fault))


def compare(source, parts):
    ahead = deque()
    received = missing = extra = 0
    for part, rows in enumerate(parts):
        for index, digest in enumerate(rows):
            received += 1
            if not ahead:
                ahead.extend(islice(source, 1))
            if not ahead or ahead[0][1] != digest:
                # A match later in the bounded window gives an exact missing
                # interval. Never treat a resynchronisation as a pass.
                ahead.extend(islice(source, 2048 - len(ahead)))
                offset = next((i for i, item in enumerate(ahead) if item[1] == digest), None)
                if offset is None:
                    extra += 1
                    if extra < 10:
                        print(f"Unexpected packet {index} in part {part+1}", flush=True)
                    continue
                if missing < 480000:
                    print(f"Part {part+1} packet {index} missing {offset} AAC units "
                          f"from frame {ahead[0][0]} ({ahead[0][0]/48000:.6f}s)", flush=True)
                missing += offset * 1024
                for _ in range(offset):
                    ahead.popleft()
            ahead.popleft()
    tail = len(ahead) + sum(1 for _ in source)
    print(f"AAC audit {received} received, {missing} skipped encoded frames, {tail} absent tail packets, "
          f"{extra} repeated or unexpected packets", flush=True)
    assert received and not (missing or extra or tail)


def verify(trace, recordings, frames):
    # Keep measuring missing or repeated content even if PTS is damaged.
    clocks = []
    compare(encoded(trace, frames), (hashes(path, clocks) for path in recordings))
    for clock in clocks:
        check_clock(*clock)

def verify_receipt(trace, frames, delivery):
    # Hash binary digests in original encoding order, independently of
    # the primary and spare receiver files and their packet timestamps.
    seal = delivery["encoded_audio"]
    digest = hashlib.sha256()
    count = 0
    for start, unit in encoded(trace, frames):
        if count == 0:
            assert start == -seal["leading_frames"]
        count += 1
        digest.update(bytes.fromhex(unit))
    assert seal["units"] == count and seal["channels"] == 2
    assert seal["first_pcm_frame"] == 0 and seal["pcm_frames"] == frames
    assert 0 <= seal["trailing_frames"] == count * 1024 - frames - seal["leading_frames"] < 1024
    assert digest.hexdigest() == seal["sha256_of_unit_sha256"]
    print(f"Verified encoder receipt for {count} access units and {frames} stereo PCM frames", flush=True)
