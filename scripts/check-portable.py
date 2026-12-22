"""Independent checks of generated Linux and Windows Studio stream takes."""
import array
import json
import math
from operator import mul
from pathlib import Path
import runpy
import sys
import wave

movie = runpy.run_path(str(Path(__file__).with_name("check-mkv.py")))
quiet_runs = runpy.run_path(str(Path(__file__).with_name("check-pilots.py")))["quiet_runs"]
probe = movie["probe"]
decode = movie["decode"]


def local(root, silent=False):
    files = list(root.glob("Video test */Video-001.mkv")) or list(root.glob("Video test */Video.mkv"))
    path, = files
    cue, = [json.loads(line) for line in path.with_name("Cues.jsonl").read_text().splitlines()]
    assert cue["title"] == "Test cue" and 1200 <= cue["movie_ms"] <= 2000, cue
    if silent:
        assert not list(path.parent.glob("*.wav"))
        assert len(probe(path, "-show_streams")["streams"]) == 1
        return None
    movie["check_sound"](path, probe(path, "-show_format"))
    with wave.open(str(path.with_name("Audio-001.wav")), "rb") as wav:
        assert wav.getnframes() >= 5500 * 48
        return wav.getnframes()


def tones(data):
    # Both channels, through every 50 ms window, including the network pause.
    # A 50 ms window contains exactly 22 and 44 complete pilot cycles.
    block = 2400
    phase = [2 * math.pi * i / 48000 for i in range(block)]
    waves = [([math.sin(f * t) for t in phase], [math.cos(f * t) for t in phase]) for f in [440, 880]]

    def amplitude(samples, basis):
        return math.hypot(*(sum(map(mul, samples, w)) for w in basis)) * 2 / block

    for channel, wave in enumerate(waves):
        for i in range(0, len(data) // 2 - block + 1, block):
            samples = data[2*i+channel:2*(i+block):2]
            level = amplitude(samples, wave)
            other = amplitude(samples, waves[1-channel])
            expected = (.25 if channel == 0 else .125) * (3 if i % 48000 < 4800 else 1)
            assert abs(level - expected) < .03 and abs(other) < .01, (i, channel, level, other)


def received(path, label, *, samples=None, silent=False, stopped=False, minimum=2):
    streams = probe(path, "-show_streams")["streams"]
    assert len(streams) == (1 if silent else 2)
    video, = [s for s in streams if s["codec_name"] == "h264"]
    assert (video["width"], video["height"]) == (1280, 720)
    pictures = probe(path, "-select_streams", "v", "-show_packets",
                     "-show_entries", "packet=dts_time,pts_time,duration_time")["packets"]
    times = [float(p["pts_time"]) for p in pictures]
    assert times[-1] - times[0] >= minimum and all(0 < b-a < 1 for a, b in zip(times, times[1:]))
    pixels = decode(path, "-map", "0:v", "-vf", "scale=1:1,format=gray",
                    "-fps_mode", "passthrough", "-enc_time_base", "1:1000000", "-f", "rawvideo")
    assert len(pixels) == len(times) and max(pixels) > 220 and min(pixels) < 180
    print(f"{label} · {len(times)} pictures · {int(video['bit_rate']) // 1000} kb/s H.264", flush=True)
    if silent:
        return
    audio, = [s for s in streams if s["codec_name"] == "aac"]
    assert (audio["profile"], audio["sample_rate"], audio["channels"]) == ("LC", "48000", 2)
    at = [float(p["pts_time"]) for p in probe(path, "-select_streams", "a",
          "-show_packets", "-show_entries", "packet=pts_time")["packets"]]
    assert all(abs(t - at[0] - i * 1024 / 48000) < .0011 for i, t in enumerate(at))
    # A variable-rate picture stays on screen until its sample duration
    # expires. Compare playback ends, including the last held picture.
    video_end = times[-1] + float(pictures[-1].get("duration_time", 0))
    audio_end = at[-1] + 1024 / 48000
    print(f"First picture/sound {times[0]:.3f}/{at[0]:.3f} s · last starts {times[-1]:.3f}/{at[-1]:.3f} s · ends {video_end:.3f}/{audio_end:.3f} s", flush=True)
    # Decode from the very first AAC packet. Present the first generated
    # picture with the attack of the first note, after the overlap.
    assert abs(float(pictures[0]["dts_time"]) - at[0]) < .0011
    assert abs(times[0] - at[0] - 1024 / 48000) < .0011
    assert abs(video_end - audio_end) < .25
    data = array.array("f", decode(path, "-map", "0:a", "-f", "f32le"))
    assert len(data) == len(at) * 2048
    # The first AAC unit supplies the decoder overlap. The first complete
    # note must be at full level immediately after those 1024 samples.
    data = data[2048:]
    if samples:
        if stopped:
            assert 3 * 48000 < len(data) // 2 < samples - 48000
        else:
            assert 0 <= len(data) // 2 - samples < 1024, (len(data) // 2, samples)
            # A partial AAC frame ends in zero padding. Only full windows
            # of actual source samples have the expected pilot amplitude.
            del data[2*samples:]
    assert int(audio["bit_rate"]) >= 290000
    gaps = quiet_runs(data, 1)
    assert not gaps, ("Missing pilot audio (side, start ms, length ms)", gaps[:10])
    tones(data)
    print(f"{len(at)} contiguous AAC packets · {int(audio['bit_rate']) // 1000} kb/s · both pilots verified", flush=True)


def motion(root):
    # Timestamps alone can hide a long run of held pictures. The generated
    # noise changes on each frame in the middle band. Compare small patches
    # after decoding, ignoring minor compression changes on a repeated image.
    path, = root.glob("Video test */Stream.mp4")
    packets = probe(path, "-select_streams", "v", "-show_packets",
                    "-show_entries", "packet=pts_time,duration_time")["packets"]
    times = [float(p["pts_time"]) for p in packets]
    pixels = decode(path, "-map", "0:v", "-vf", "crop=120:120:200:200,scale=40:40,format=gray",
                    "-fps_mode", "passthrough", "-enc_time_base", "1:1000000", "-f", "rawvideo")
    assert len(pixels) == 1600 * len(times)
    previous = pixels[:1600]
    changes = [times[0]]
    for i, t in enumerate(times[1:], 1):
        current = pixels[i*1600:(i+1)*1600]
        if sum(abs(a-b) for a, b in zip(previous, current)) > 6 * 1600:
            changes.append(t)
            previous = current
    changes.append(times[-1] + float(packets[-1]["duration_time"]))
    worst = max(b-a for a, b in zip(changes, changes[1:]))
    print(f"{len(changes)-2} visible changes · longest unchanged patch {worst:.3f} s")
    assert worst < 1.5, "Generated motion held too long"


def pressure(path):
    packets = probe(path, "-select_streams", "v", "-show_packets",
                    "-show_entries", "packet=pts_time,size")["packets"]
    def rate(start):
        return sum(int(p["size"]) for p in packets if start <= float(p["pts_time"]) < start+2) * 4
    initial, reduced = rate(0), rate(6)
    print(f"Video before the stall {initial} b/s · after {reduced} b/s", flush=True)
    assert 0 < reduced < initial * .88


def rehearsal(root, silent=False):
    samples = local(root, silent)
    copy, = root.glob("Video test */Stream.mp4")
    received(copy, "Rehearsal", samples=samples, silent=silent, minimum=5)


def mono(path):
    audio, = probe(path, "-select_streams", "a", "-show_streams")["streams"]
    assert (audio["profile"], audio["sample_rate"], audio["channels"]) == ("LC", "44100", 2)
    assert int(audio["bit_rate"]) >= 290000
    pictures = probe(path, "-select_streams", "v", "-show_packets",
                     "-show_entries", "packet=dts_time,pts_time")["packets"]
    # Ten generated frames at 200 ms intervals, offset by one AAC unit.
    # RTMP timestamps use integer milliseconds, so 1024 at 44.1 kHz is 23 ms.
    assert float(pictures[0]["dts_time"]) == 0
    assert [float(p["pts_time"]) for p in pictures] == [(23 + i * 200) / 1000 for i in range(10)]
    data = array.array("f", decode(path, "-map", "0:a", "-f", "f32le"))[2048:]
    assert 88200 <= len(data) // 2 < 88200 + 1024
    delta = math.sqrt(sum((a-b)**2 for a, b in zip(data[::2], data[1::2])) * 2 / len(data))
    assert delta < .005
    basis = [math.sin(440 * math.tau * j / 44100) for j in range(4410)]
    for channel in range(2):
        for i in range(0, 88200, 4410):
            chunk = data[2*i+channel:2*(i+4410):2]
            assert abs(sum(map(mul, chunk, basis)) / 2205 - .3) < .01
    print(f"44.1 kHz mono · both channels verified · RMS difference {delta:.6f}")


if __name__ == "__main__":
    if sys.argv[1] == "--gap":
        received(Path(sys.argv[2]), "1.5 s camera gap", samples=144000)
    elif sys.argv[1] == "--backlog":
        received(Path(sys.argv[2]), "3 s encoder backlog", samples=144000)
    elif sys.argv[1] == "--mono":
        mono(Path(sys.argv[2]))
    else:
        rehearsal(Path(sys.argv[1]), "--silent" in sys.argv)
        if "--motion" in sys.argv:
            motion(Path(sys.argv[1]))
