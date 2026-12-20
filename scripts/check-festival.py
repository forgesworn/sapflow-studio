"""Four real-time two-hour sets. The changeovers include independent decoding."""
import os
from pathlib import Path
import runpy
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


if __name__ == "__main__":
    if not __debug__ or len(sys.argv) != 3:
        sys.exit("Usage without -O: check-festival.py AUDIT_MOVIE_CHECK SAPFLOW")
    script = Path(__file__).with_name("check-gig.py")
    festival(*(str(Path(p).resolve(strict=True)) for p in sys.argv[1:]),
             runpy.run_path(str(script))["run"])
