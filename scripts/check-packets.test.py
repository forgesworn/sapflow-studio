"""Regression tests for exact, ordered AAC delivery through recording cuts."""
from pathlib import Path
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

    def test_require_encoder_clock_and_both_edges(self):
        with tempfile.TemporaryDirectory() as tmp:
            trace = Path(tmp) / "encoder.log"
            lines = ["SFPrime 2112"] + [f"SFAAC {pts} {'a'*64}" for pts in [-1088, -64, 960]]
            trace.write_text("\n".join(lines))
            read = audit["encoded"]
            self.assertEqual(len(list(read(trace, 1600))), 3)
            for wrong in [lines[:-1], lines[1:], [lines[0], *lines[2:]], [*lines, lines[-1]]]:
                trace.write_text("\n".join(wrong))
                with self.assertRaises(AssertionError):
                    list(read(trace, 1600))


if __name__ == "__main__":
    unittest.main()
