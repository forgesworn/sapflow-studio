import contextlib
import io
import os
from pathlib import Path
import runpy
import unittest

festival = runpy.run_path(str(Path(__file__).with_name("check-festival.py")))["festival"]


class Sets(unittest.TestCase):
    def test_clean_up_and_report_early_failure_after_all_four_sets(self):
        seen = []
        before = os.environ.copy()

        def fail_once(movie, server, seconds, root, mode):
            self.assertEqual((movie, server, seconds, mode), ("movie", "server", 7200, "--retained"))
            self.assertEqual(os.getenv("STUDIO_AUDIT_AAC"), "1")
            self.assertEqual("STUDIO_TEST_DRAIN_CUT" in os.environ, len(seen) in (0, 3))
            self.assertTrue(root.is_dir() and not any(path.exists() for path in seen))
            seen.append(root)
            if len(seen) == 2:
                raise RuntimeError("simulated failure")

        with contextlib.redirect_stderr(io.StringIO()), self.assertRaisesRegex(SystemExit, r"\[2\]"):
            festival("movie", "server", fail_once)
        self.assertEqual(len(seen), 4)
        self.assertFalse(any(path.exists() for path in seen))
        self.assertEqual(os.environ.copy(), before)


if __name__ == "__main__":
    unittest.main()
