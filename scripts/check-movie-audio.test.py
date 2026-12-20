"""The decoded movie clock must agree with both WAV channels at every roll."""
import array
from contextlib import redirect_stdout
import io
from pathlib import Path
import random
import runpy
import subprocess
import tempfile
import unittest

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


if __name__ == "__main__":
    unittest.main()
