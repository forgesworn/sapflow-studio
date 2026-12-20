"""Regression tests for exact, ordered AAC delivery through recording cuts."""
from pathlib import Path
import hashlib
import runpy
import tempfile
import unittest

audit = runpy.run_path(str(Path(__file__).with_name("check-packets.py")))


class Audit(unittest.TestCase):
    def test_order_and_content_not_duration(self):
        def verify(*parts):
            audit["compare"](((i * 1024, v) for i, v in enumerate("abcde")), parts)
        verify("a", "bcd", "e")
        for bad in ("acde", "abbde", "abdce", "abcd", "aacde", "abcdef", ""):
            with self.assertRaises(AssertionError, msg=bad):
                verify(bad)

    def test_identical_payloads_do_not_excuse_a_clock_jump(self):
        check = audit["check_clock"]
        check(0, 0, None)
        check(32, 48, None)
        check(32, 96, None)
        for step, offset in [(33, 48), (32, 97), (3056, 3040)]:
            with self.assertRaisesRegex(AssertionError, "sample grid"):
                check(step, offset, ("generated.mp4", 53, step, offset))

    def test_require_encoder_clock_and_both_edges(self):
        with tempfile.TemporaryDirectory() as tmp:
            trace = Path(tmp) / "encoder.log"
            lines = ["SFPrime 2112"] + [f"SFAAC {pts} {'a'*64}" for pts in [-1088, -64, 960]]
            trace.write_text("\n".join(lines))
            digest = hashlib.sha256(bytes.fromhex("aa"*96)).hexdigest()
            seal = dict(units=3, channels=2, leading_frames=1088, trailing_frames=384, pcm_frames=1600,
                        first_pcm_frame=0, sha256_of_unit_sha256=digest)
            audit["verify_receipt"](trace, 1600, {"encoded_audio": seal})
            for key, wrong in [("units", 2), ("leading_frames", 1087), ("trailing_frames", 383),
                               ("first_pcm_frame", 1), ("sha256_of_unit_sha256", "b"*64)]:
                with self.assertRaises(AssertionError):
                    audit["verify_receipt"](trace, 1600, {"encoded_audio": {**seal, key: wrong}})
            read = audit["encoded"]
            self.assertEqual(len(list(read(trace, 1600))), 3)
            for wrong in [lines[:-1], lines[1:], [lines[0], *lines[2:]], [*lines, lines[-1]]]:
                trace.write_text("\n".join(wrong))
                with self.assertRaises(AssertionError):
                    list(read(trace, 1600))


if __name__ == "__main__":
    unittest.main()
