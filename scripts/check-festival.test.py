import contextlib
import io
import os
from pathlib import Path
import runpy
import unittest
from unittest.mock import patch

script = runpy.run_path(str(Path(__file__).with_name("check-festival.py")))
festival = script["festival"]


class Sets(unittest.TestCase):
    def test_desk_checks_four_independent_sets_with_the_declared_faults(self):
        before = os.environ.copy()
        with patch("subprocess.run") as run:
            festival("movie", "server", script["desk_set"])
        self.assertEqual(os.environ.copy(), before)
        self.assertEqual(run.call_count, 4)
        roots = set()
        for call, (cut, again) in zip(run.call_args_list, [(7, True), (10, False), (8, False), (10, True)]):
            self.assertEqual(call.args[0][-3:], ["movie", "server", "7200"])
            self.assertTrue(call.kwargs["check"])
            env = call.kwargs["env"]
            for suffix in ("FESTIVAL_SET", "PICTURE_CLOCK", "MUSIC", "TS_CONCERT", "RELAY_FAULT"):
                self.assertEqual(env["STUDIO_TEST_" + suffix], "1")
            self.assertEqual("STUDIO_TEST_DRAIN_CUT" in env, again)
            self.assertEqual(env["STUDIO_TEST_BLACKOUT_SECONDS"], str(cut))
            roots.add(env["TMPDIR"])
        self.assertEqual(len(roots), 4)
        self.assertFalse(any(Path(root).exists() for root in roots))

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
