"""The decoded movie clock must agree with both WAV channels at every roll."""
import array
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import random
import runpy
import subprocess
import tempfile
import unittest
from unittest.mock import patch

here = Path(__file__).parent
gig = runpy.run_path(str(here / "check-gig.py"))
verify_stems = gig["verify_stems"]


class MovieTest(unittest.TestCase):
    def setUp(self):
        store = tempfile.TemporaryDirectory()
        self.addCleanup(store.cleanup)
        self.base = Path(store.name)
        self.tracks = [self.base / f"Dry channel {channel:02}" for channel in (1, 2)]
        for track in self.tracks:
            track.mkdir()
        self.wav = []
        self.audio = array.array("f")
        rng = random.Random(92343)
        for part in (1, 2):
            values = [rng.randrange(-4000000, 4000000) for _ in range(3200)]
            self.audio.extend(value / 8388608 for value in values)
            name = f"Audio-{part:03}.wav"
            self.wav.append(self.base / name)
            for i, directory in enumerate([self.base, *self.tracks]):
                pcm = values if i == 0 else values[i - 1::2]
                raw = b"".join(v.to_bytes(3, "little", signed=True) for v in pcm)
                header = bytearray(60)
                header[:4] = b"RIFF"
                header[22] = 1 if i else 2
                header[34] = 24
                header[56:] = len(raw).to_bytes(4, "little")
                (directory / name).write_bytes(header + raw)

    def test_cross_roll_loss_repeat_and_channel_swap(self):
        checker = self.base / "audit"
        subprocess.run(["cc", "-Wall", "-Werror", "-O2", here / "check-movie-audio.c",
                        "-lm", "-o", checker], check=True)

        def result(audio):
            return subprocess.run([checker, *self.wav], input=audio.tobytes(), capture_output=True).returncode
        pcm = self.audio
        self.assertEqual(result(pcm), 0)
        self.assertEqual(result(pcm + pcm[:2046]), 0)
        self.assertEqual(result(pcm + pcm[:2048]), 6)
        self.assertEqual(result(pcm[:-2]), 2)
        self.assertEqual(result(pcm[:3200] + pcm[3202:] + pcm[-2:]), 4)
        self.assertEqual(result(pcm[:3200] + pcm[3198:-2]), 4)
        swapped = pcm[:]
        swapped[0::2], swapped[1::2] = pcm[1::2], pcm[0::2]
        self.assertEqual(result(swapped), 4)

    def test_trend_retains_last_partial_minute(self):
        self.assertIsNone(gig["rss_quarters"]([1, 2]))
        self.assertEqual(gig["rss_quarters"]([1, 2, 999, 4, 5, 6, 7, 8, 9, 10, 11, 15, 15]),
                         [2, 5, 8, 13])

    def test_one_altered_dry_sample_after_roll(self):
        with redirect_stdout(io.StringIO()):
            verify_stems(self.wav, [1600, 1600])
        path = self.tracks[1] / self.wav[1].name
        original = path.read_bytes()
        path.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
        with self.assertRaises(AssertionError):
            verify_stems(self.wav, [1600, 1600])

    def test_short_master_still_checks_samples_clock_and_dry_inputs(self):
        for directory in [self.base, *self.tracks]:
            (directory / self.wav[1].name).unlink()
        header = dict(scope="mac-master-pcm-clock", sample_rate=48000)
        finish = dict(kind="finish", clean_close=True, actual_frames=1600, total_frames=1600,
                      events_logged=0, events_dropped=0, quality="clean")
        (self.base / "Clock-check.jsonl").write_text(json.dumps(header) + "\n" + json.dumps(finish))
        client = {"STUDIO_TEST_DESK": "1"}
        output = io.StringIO()
        with redirect_stdout(output), patch.object(subprocess, "run") as samples:
            with self.assertRaisesRegex(AssertionError, "Short WAV by 46400 stereo frames"):
                gig["verify_master"](self.base, "verifier", client, 1)
            samples.assert_called_once_with(["verifier", self.wav[0]], check=True, timeout=120, env=client)
        self.assertIn("Clock clean, 1600 actual frames", output.getvalue())
        self.assertIn("Verified both dry inputs against all 1600 programme frames", output.getvalue())

        # A corrupt sample in a short prefix must still be reported first.
        failure = subprocess.CalledProcessError(4, "verifier")
        with redirect_stdout(output), patch.object(subprocess, "run", side_effect=failure):
            with self.assertRaises(subprocess.CalledProcessError) as error:
                gig["verify_master"](self.base, "verifier", client, 1)
        self.assertIs(error.exception, failure)


if __name__ == "__main__":
    unittest.main()
