"""Check the generated stereo dropout run against both the WAV and private AAC copy."""
from array import array
import json
from pathlib import Path
import runpy
import sys
import wave

movie = runpy.run_path(str(Path(__file__).with_name("check-mkv.py")))
probe, decode = movie["probe"], movie["decode"]


def quiet(tenth, channel):
    return (40 <= tenth < 60 or 100 <= tenth < 105 or
            (10 <= tenth < 30 if channel else 70 <= tenth < 90))


def verify(root):
    folder, = root.glob("Video test *")
    master = folder / "Audio-001.wav"
    report = (folder / "Audio checks.txt").read_text().splitlines()
    assert [line.split("\t")[1:] for line in report[3:]] == [
        [f"00:00:0{n}.0", f"00:00:0{n}.0", f"00:00:0{n+2}.0", side]
        for n, side in ((1, "Right"), (4, "Left"), (4, "Right"), (7, "Left"))
    ], report
    cue, = (folder / "Cues.jsonl").read_text().splitlines()
    assert json.loads(cue)["title"] == "Test cue"
    with wave.open(str(master), "rb") as wav:
        assert (wav.getnchannels(), wav.getsampwidth(), wav.getframerate()) == (2, 3, 48000)
        count = wav.getnframes()
        assert count >= 12 * 48000
        pcm = wav.readframes(count)
    mkv_name = "Video-001.mkv" if (folder / "Video-001.mkv").exists() else "Video.mkv"
    portable = (folder / mkv_name).exists()
    if portable:
        assert decode(folder / mkv_name, "-map", "0:a", "-f", "s24le") == pcm

    received = folder / "Stream.mp4"
    audio, = probe(received, "-select_streams", "a", "-show_streams")["streams"]
    assert (audio["codec_name"], audio["sample_rate"], audio["channels"]) == ("aac", "48000", 2)
    packets = probe(received, "-select_streams", "a", "-show_packets",
                    "-show_entries", "packet=pts_time")["packets"]
    times = [float(p["pts_time"]) for p in packets]
    assert all(abs(t - times[0] - i * 1024 / 48000) < .0011 for i, t in enumerate(times))
    lead = 1024 if portable else 1088
    samples = array("f", decode(received, "-map", "0:a", "-f", "f32le"))[lead*2:]
    assert abs(len(samples)//2 - count) < 1024, (len(samples)//2, count)
    for tenth in range(120):
        start = tenth * 4800
        for ch in range(2):
            silent = quiet(tenth, ch)
            raw = pcm[6*start:6*(start+4800)]
            zero = all(not any(raw[ch*3+b::6]) for b in range(3))
            assert zero == silent, ("WAV", tenth, ch)
            # AAC can smear a transition. Check the middle 50 ms of each
            # 100 ms interval, including the intentionally unflagged pause.
            window = samples[2*(start+1200)+ch:2*(start+3600)+ch:2]
            power = sum(v*v for v in window) / 2400
            assert power < 0.001**2 if silent else power > 0.01**2, (tenth, ch, power)
    print(f"{count} WAV frames · {len(times)} contiguous AAC packets · "
          "240 channel windows verified · 3 incidents · 500 ms pause ignored")


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
