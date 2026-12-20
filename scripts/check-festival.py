"""Four real-time two-hour sets. The changeovers include independent decoding."""
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import time
import traceback


def programme():
    for offset, blackout, recut in [(91, 7, True), (481, 10, False),
                                     (807, 8, False), (791, 10, True)]:
        settings = dict(STUDIO_TEST_CUT_OFFSET_MS=str(offset),
                        STUDIO_TEST_BLACKOUT_SECONDS=str(blackout),
                        STUDIO_TEST_RELAY_FAULT="1", STUDIO_AUDIT_AAC="1")
        if recut:
            settings["STUDIO_TEST_DRAIN_CUT"] = "1"
        yield settings


def festival(movie, server, run):
    failures = []
    for number, settings in enumerate(programme(), 1):
        print(f"Set {number} starting at {time.asctime(time.gmtime())} UTC", flush=True)
        old = os.environ.copy()
        try:
            os.environ.pop("STUDIO_TEST_DRAIN_CUT", None)
            os.environ.update(settings)
            with tempfile.TemporaryDirectory(prefix="studio-festival-") as tmp:
                run(movie, server, 7200, Path(tmp), "--retained")
        except Exception:
            failures.append(number)
            traceback.print_exc()
        finally:
            for key in {*settings, "STUDIO_TEST_DRAIN_CUT"}:
                if key in old:
                    os.environ[key] = old[key]
                else:
                    os.environ.pop(key, None)
        print(f"Set {number} {'FAILED' if number in failures else 'passed'}", flush=True)
    if failures:
        raise SystemExit(f"Failed sets {failures}")


def desk_set(movie, server, seconds, root, mode):
    # Give each set a new mounted volume for the second drive. Let the
    # shell's EXIT trap detach it even if the generated publisher fails.
    assert mode == "--retained"
    script = Path(__file__).resolve().with_name("check-desk-gig.sh")
    env = dict(os.environ, STUDIO_TEST_FESTIVAL_SET="1", STUDIO_TEST_PICTURE_CLOCK="1",
               STUDIO_TEST_MUSIC="1", STUDIO_TEST_TS_CONCERT="1", TMPDIR=str(root))
    subprocess.run(["bash", script, movie, server, str(seconds)], check=True, env=env)


if __name__ == "__main__":
    args = sys.argv[1:]
    desk = args[:1] == ["--desk"]
    if desk:
        args = args[1:]
    if not __debug__ or len(args) != 2:
        sys.exit("Usage without -O: check-festival.py [--desk] AUDIT_MOVIE_CHECK SAPFLOW")
    script = Path(__file__).with_name("check-gig.py")
    festival(*(str(Path(p).resolve(strict=True)) for p in args),
             desk_set if desk else runpy.run_path(str(script))["run"])
