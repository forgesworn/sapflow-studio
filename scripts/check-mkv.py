"""Check a portable movie-check run with independent decoders. No camera access."""
import json
import subprocess
import sys
import wave
from fractions import Fraction
from pathlib import Path


def probe(path, *args):
    return json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", *args, "-of", "json", path
    ]))


def decode(path, *args):
    return subprocess.check_output([
        "ffmpeg", "-v", "error", "-xerror", "-i", path, *args, "-"
    ])


def sample(pcm, index, channel):
    start = index * 6 + channel * 3
    return int.from_bytes(pcm[start:start + 3], "little", signed=True) / 8388608


def check_sound(path, data):
    with wave.open(str(path.with_name("Audio-001.wav")), "rb") as wav:
        assert (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) == (48000, 2, 3)
        frames = wav.getnframes()
        pcm = wav.readframes(frames)
    assert frames >= 3400 * 48
    assert decode(path, "-map", "0:a", "-f", "s24le") == pcm
    assert abs(float(data["format"]["duration"]) - frames / 48000) < 0.00001
    packets = probe(path, "-select_streams", "a", "-show_packets")["packets"]
    cursor = 0
    for packet in packets:
        assert abs(float(packet["pts_time"]) - cursor / 48000) < 0.000002
        cursor += int(packet["size"]) // 6
    assert cursor == frames
    for channel, freq, level in [(0, 440, 0.25), (1, 880, 0.125)]:
        for second in range(3):
            start = second * 48000
            for offset, gain in [(0, 3), (12000, 1)]:
                window = [sample(pcm, start + offset + n, channel) for n in range(4800)]
                assert abs(max(window) - gain * level) < .002
                crossings = sum(a < 0 <= b for a, b in zip(window, window[1:]))
                assert abs(crossings * 10 - freq) <= 10
    print(f"Stereo 48 kHz · {frames} identical 24-bit frames in WAV and MKV · {len(packets)} contiguous packets")


def check(path):
    data = probe(path, "-show_streams", "-show_format")
    streams = data["streams"]
    audio = len(streams) == 2
    assert [s["codec_name"] for s in streams] == (["mjpeg", "pcm_s24le"] if audio else ["mjpeg"])
    assert (streams[0]["width"], streams[0]["height"]) == (1280, 720)
    assert 20 < Fraction(streams[0]["avg_frame_rate"]) < 35, streams[0]["avg_frame_rate"]
    cue, = [json.loads(line) for line in path.with_name("Cues.jsonl").read_text().splitlines()]
    assert cue["title"] == "Opening act" and 550 <= cue["movie_ms"] <= 1100
    frames = probe(path, "-show_frames", "-select_streams", "v")["frames"]
    times = [float(frame["pts_time"]) for frame in frames]
    assert all(frame["pts"] == frame["pkt_dts"] for frame in frames)
    assert len(times) >= (85 if audio else 30) and times[0] == 0
    assert all(a < b for a, b in zip(times, times[1:]))
    assert 0 < cue["frames_written"] <= len(times)
    pixels = decode(path, "-map", "0:v", "-vf", "scale=1:1,format=gray",
                    "-fps_mode", "passthrough", "-enc_time_base", "1:1000000", "-f", "rawvideo")
    assert len(pixels) == len(times) and min(pixels) < 180
    flashes = [t for i, t in enumerate(times) if pixels[i] > 220 and (i == 0 or pixels[i - 1] < 180)]
    assert len(flashes) == (4 if audio else 2), flashes
    assert max(abs(i - t) for i, t in enumerate(flashes)) < .04
    if audio:
        check_sound(path, data)
    else:
        assert not list(path.parent.glob("*.wav"))
    print(f"{len(times)} MJPEG frames · flash times {flashes} · cue at {cue['movie_ms']} ms")
    return audio


def check_pressure(folder):
    files = list(folder.glob("*/Video-001.mkv")) or list(folder.glob("*/Video.mkv"))
    path, = files
    frames = probe(path, "-show_frames", "-select_streams", "v")["frames"]
    assert len(frames) == 6
    with wave.open(str(path.with_name("Audio-001.wav")), "rb") as wav:
        assert wav.getnframes() == 24 * 1600
        pcm = wav.readframes(wav.getnframes())
    assert pcm == decode(path, "-map", "0:a", "-f", "s24le")
    for n in range(24):
        assert sample(pcm, n * 1600, 0) == (n + 1) / 32
        assert sample(pcm, n * 1600, 1) == -(n + 1) / 32
    print("Blocked writer · 18 of 24 pictures shed · all 38,400 stereo frames intact")


if __name__ == "__main__":
    files = list(Path(sys.argv[1]).glob("*/Video-001.mkv")) or list(Path(sys.argv[1]).glob("*/Video.mkv"))
    assert len(files) == 2, "Pass a fresh directory containing one movie-check run"
    assert sorted(check(path) for path in files) == [False, True]
    if len(sys.argv) > 2:
        check_pressure(Path(sys.argv[2]))
