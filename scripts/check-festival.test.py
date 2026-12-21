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
    def test_no_accidental_day_or_ambiguous_selection(self):
        with patch("subprocess.run") as run, self.assertRaises(TypeError):
            festival("movie", "server", script["desk_set"])
        run.assert_not_called()
        for flags in ([], ["--full"], ["--full-day", "--quick"]):
            with self.subTest(flags=flags), contextlib.redirect_stderr(io.StringIO()), \
                    patch("subprocess.run") as run, self.assertRaises(SystemExit) as error:
                script["main"]([*flags, "--desk", __file__, __file__])
            self.assertEqual(error.exception.code, 2)
            run.assert_not_called()

    def test_explicit_profiles_preserve_the_same_four_opening_cuts(self):
        for option, seconds, label in [("--quick", "92", "Short fault rehearsal only"),
                                       ("--full-day", "7200", "Full-day endurance")]:
            with self.subTest(option=option), contextlib.redirect_stdout(io.StringIO()) as log, \
                    patch("subprocess.run") as run:
                script["main"](["--desk", option, __file__, __file__])
                self.assertEqual([call.args[0][-1] for call in run.call_args_list], [seconds] * 4)
                self.assertEqual([call.kwargs["env"]["STUDIO_TEST_CUT_OFFSET_MS"]
                                  for call in run.call_args_list], ["91", "481", "807", "791"])
                self.assertTrue(log.getvalue().endswith(f"{label} passed\n"))

    def test_desk_checks_four_independent_sets_with_the_declared_faults(self):
        before = os.environ.copy()
        with contextlib.redirect_stdout(io.StringIO()), patch("subprocess.run") as run:
            festival("movie", "server", script["desk_set"], quick=False)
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

        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()), \
                self.assertRaisesRegex(SystemExit, r"\[2\]"):
            festival("movie", "server", fail_once, quick=False)
        self.assertEqual(len(seen), 4)
        self.assertFalse(any(path.exists() for path in seen))
        self.assertEqual(os.environ.copy(), before)


if __name__ == "__main__":
    unittest.main()
