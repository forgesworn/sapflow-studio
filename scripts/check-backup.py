"""Decode generated 10 s private rehearsals and compare both drives."""
import json
from pathlib import Path
import runpy
import sys
import wave

tools = runpy.run_path(str(Path(__file__).with_name("check-drive.py")))
sound, probe = tools["sound"], tools["probe"]


def check(root, backup, mode):
    folder, = (root / mode).glob("Video test *")
    copy = backup / ("WAV backup - " + folder.name)
    cues = (folder / "Cues.jsonl").read_bytes()
    assert cues == (copy / "Cues.jsonl").read_bytes()
    first, late = map(json.loads, cues.splitlines())
    assert first["title"] == "Test cue" and late["movie_ms"] >= 8000
    wav = "Audio-001.wav"
    good, other = (copy, folder) if mode == "main-failed" else (folder, copy)
    with wave.open(str(good / wav), "rb") as f:
        assert (f.getnchannels(), f.getframerate(), f.getsampwidth()) == (2, 48000, 3)
        n = f.getnframes()
        pcm = f.readframes(n)
    assert n >= 480000 and len(pcm) == n * 6 and n == sound(good / wav)
    assert pcm[288000:] == pcm[:-288000], "Generated sequence changed"
    if mode in ("main-failed", "failed"):
        prefix = (other / wav).read_bytes()[60:]
        assert 96000 <= len(prefix) // 6 < 100800 and pcm.startswith(prefix)
    else:
        assert (good / wav).read_bytes() == (other / wav).read_bytes()
    portable = (folder / "Video-001.mkv").exists() or (folder / "Video.mkv").exists()
    name = ("Video-001.mkv" if (folder / "Video-001.mkv").exists() else "Video.mkv") if portable else ("Video-001.mp4" if (folder / "Video-001.mp4").exists() else "Video.mp4")
    local = sound(folder / name)
    assert abs(local - n) < 4096, (local, n)
    stream = folder / "Stream.mp4"
    received = sound(stream) - (1024 if portable else 1088)
    assert abs(received - n) < 1024, (received, n)
    packets = probe(stream, "-select_streams", "a", "-show_packets",
                    "-show_entries", "packet=pts_time")["packets"]
    at = [float(p["pts_time"]) for p in packets]
    assert all(abs(t - at[0] - i * 1024 / 48000) < .0011 for i, t in enumerate(at))
    print(f"{mode} · {n} stereo frames · {len(at)} consecutive AAC packets · "
          f"both pilots present · matched cues through {late['movie_ms']} ms")


if __name__ == "__main__":
    for scenario in ("clean", "main-failed", "failed", "slow", "low"):
        check(Path(sys.argv[1]), Path(sys.argv[2]), scenario)
