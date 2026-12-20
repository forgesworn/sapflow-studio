"""Generated stereo audio through a seven-second camera interruption on macOS."""
from array import array
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

quiet_runs = runpy.run_path(str(Path(__file__).with_name("check-pilots.py")))["quiet_runs"]


def check(exe, opening):
    with tempfile.TemporaryDirectory() as root:
        subprocess.run([exe, root, "--rehearse", "--seconds=12"], check=True,
                       timeout=45, env={**os.environ, "STUDIO_TEST_CAMERA_LOSS": "1",
                           "STUDIO_TEST_OPENING_LOSS": str(int(opening)), "STUDIO_TEST_TITLE": "1"})
        paths = [p for p in Path(root).rglob("*") if p.suffix.lower() in (".wav", ".mov", ".mp4")]
        assert len(paths) == 3, [p.name for p in paths]
        for path in paths:
            samples = array("h")
            samples.frombytes(subprocess.check_output([
                "ffmpeg", "-v", "error", "-i", path, "-map", "0:a:0", "-t", "15",
                "-f", "s16le", "-ar", "48000", "-ac", "2", "-"], timeout=12))
            gaps = quiet_runs(samples, 32768)
            assert 11900 <= len(samples) / 96 <= 12500, (path.name, len(samples) / 96)
            assert not gaps, (path.name, gaps[:5])
            print(path.name, len(samples) // 2, "decoded stereo frames, no interior quiet runs")
            if path.suffix.lower() != ".wav":
                def picture(at):
                    return subprocess.check_output([
                        "ffmpeg", "-v", "error", "-ss", str(at), "-i", path,
                        "-map", "0:v:0", "-frames:v", "1", "-vf", "scale=32:18",
                        "-pix_fmt", "rgb24", "-f", "rawvideo", "-"], timeout=12)
                before, during, after = (picture(t) for t in (1, 5, 10))
                assert len(before) == len(during) == len(after) == 32 * 18 * 3
                inactive = before if opening else during
                for active in ((during, after) if opening else (before, after)):
                    assert sum(abs(a - b) for a, b in zip(active, inactive)) > len(active) * 15
                # A static portion of the generated source and of the holding picture.
                # Count the white letters, excluding the timing flash and moving sweep.
                def title_pixels(at):
                    return sum(v > 195 for v in subprocess.check_output([
                        "ffmpeg", "-v", "error", "-ss", str(at), "-i", path,
                        "-map", "0:v:0", "-frames:v", "1", "-vf", "crop=280:38:166:590",
                        "-pix_fmt", "gray", "-f", "rawvideo", "-"], timeout=12))
                counts = [title_pixels(t) for t in (1, 5, 10)]
                assert counts[0] < 50 and counts[1] > 250 and counts[2] < 50, counts
                print(path.name, "title off/on/off", counts)
                if opening:
                    first = picture(0)
                    assert len(first) == len(before) and sum(abs(a-b) for a,b in zip(first,before)) < len(first) * 3
                    start = subprocess.check_output(["ffprobe", "-v", "error", "-select_streams", "v:0",
                        "-show_entries", "stream=start_time", "-of", "csv=p=0", path], timeout=10)
                    assert abs(float(start)) < .055, (path.name, start)


if __name__ == "__main__":
    for opening in (False, True):
        check(str(Path(sys.argv[1]).resolve(strict=True)), opening)
