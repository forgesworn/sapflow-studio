"""Verify the four generated drive cases, including the copies that should stop."""
from array import array
import json
from pathlib import Path
import runpy
import sys

tools = runpy.run_path(str(Path(__file__).with_name("check-mkv.py")))
probe, decode = tools["probe"], tools["decode"]
quiet_runs = runpy.run_path(str(Path(__file__).with_name("check-pilots.py")))["quiet_runs"]


def sound(path):
    audio, = probe(path, "-select_streams", "a", "-show_streams")["streams"]
    assert (audio["sample_rate"], audio["channels"]) == ("48000", 2)
    data = array("h", decode(path, "-map", "0:a", "-f", "s16le"))
    gaps = quiet_runs(data, 32768)
    assert not gaps, (path, gaps[:5])
    return len(data) // 2


def check(root, mode):
    folder, = (root / mode).glob("Video test *")
    before, after = map(json.loads, (folder / "Cues.jsonl").read_text().splitlines())
    assert before["title"] == "Test cue" and before["movie_ms"] >= 1200
    assert after["title"] == "After drive incident" and after["movie_ms"] >= 8000
    wav = folder / "Audio-001.wav"
    pcm = wav.read_bytes()[60:]
    count = sound(wav)
    if mode == "failed":
        # An interrupted file may have uncheckpointed bytes at its tail.
        assert 1 <= count / 48000 <= 2.25
        assert 2 <= len(pcm) / 288000 < 2.25
    else:
        assert count >= 480000 and count * 6 == len(pcm)
    # The two pilot signals and sync pulses repeat exactly once per second.
    assert pcm[288000:] == pcm[:-288000], (mode, "WAV sequence changed")
    portable = (folder / "Video-001.mkv").exists() or (folder / "Video.mkv").exists()
    name = ("Video-001.mkv" if (folder / "Video-001.mkv").exists() else "Video.mkv") if portable else ("Video-001.mp4" if (folder / "Video-001.mp4").exists() else "Video.mp4")
    movie = folder / name
    local = sound(movie)
    if portable:
        track = decode(movie, "-map", "0:a", "-f", "s24le")
        size = min(len(track), len(pcm))
        assert track[:size] == pcm[:size]
    if mode == "failed":
        assert local >= 10 * 48000
    else:
        assert 1.5 < local / 48000 < 7.5
    stream = folder / "Stream.mp4"
    lead = 1024 if portable else 1088
    received = sound(stream) - lead
    packets = probe(stream, "-select_streams", "a", "-show_packets",
                    "-show_entries", "packet=pts_time")["packets"]
    at = [float(p["pts_time"]) for p in packets]
    assert all(abs(t - at[0] - i * 1024 / 48000) < .0011 for i, t in enumerate(at))
    if mode == "low":
        assert 1.5 < received / 48000 < 4
    elif mode == "failed":
        assert abs(received - local) < 4096
    else:
        assert abs(received - count) < 1024, (received, count)
    print(f"{mode} · {count} WAV frames · movie {local/48000:.3f} s · "
          f"receiver {received/48000:.3f} s · {len(at)} consecutive AAC packets · "
          f"late cue {after['movie_ms']} ms")


if __name__ == "__main__":
    for scenario in ("low", "slow", "movie", "failed"):
        check(Path(sys.argv[1]), scenario)
