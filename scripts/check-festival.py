"""Four real-time sets with independent decoding. Select the duration explicitly."""
import argparse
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


def festival(movie, server, run, *, quick):
    seconds = 92 if quick else 7200
    scope = "Short fault rehearsal only" if quick else "Full-day endurance"
    print(f"{scope}, four sets of {seconds} seconds each", flush=True)
    failures = []
    for number, settings in enumerate(programme(), 1):
        print(f"Set {number} starting at {time.asctime(time.gmtime())} UTC", flush=True)
        old = os.environ.copy()
        try:
            os.environ.pop("STUDIO_TEST_DRAIN_CUT", None)
            os.environ.update(settings)
            with tempfile.TemporaryDirectory(prefix="studio-festival-") as tmp:
                run(movie, server, seconds, Path(tmp), "--retained")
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
        raise SystemExit(f"{scope} failed sets {failures}")
    print(f"{scope} passed", flush=True)


def desk_set(movie, server, seconds, root, mode):
    # Give each set a new mounted volume for the second drive. Let the
    # shell's EXIT trap detach it even if the generated publisher fails.
    assert mode == "--retained"
    script = Path(__file__).resolve().with_name("check-desk-gig.sh")
    env = dict(os.environ, STUDIO_TEST_FESTIVAL_SET="1", STUDIO_TEST_PICTURE_CLOCK="1",
               STUDIO_TEST_MUSIC="1", STUDIO_TEST_TS_CONCERT="1", TMPDIR=str(root))
    subprocess.run(["bash", script, movie, server, str(seconds)], check=True, env=env)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    duration = parser.add_mutually_exclusive_group(required=True)
    duration.add_argument("--quick", action="store_true", help="four 92-second fault checks")
    duration.add_argument("--full-day", action="store_true", help="four two-hour sets plus decoding")
    parser.add_argument("--desk", action="store_true", help="test the production desk with a second APFS volume")
    parser.add_argument("movie", type=Path)
    parser.add_argument("server", type=Path)
    args = parser.parse_args(argv)
    if not __debug__:
        parser.error("Run without -O so recording checks are active")
    script = Path(__file__).with_name("check-gig.py")
    festival(str(args.movie.resolve(strict=True)), str(args.server.resolve(strict=True)),
             desk_set if args.desk else runpy.run_path(str(script))["run"], quick=args.quick)


if __name__ == "__main__":
    main(sys.argv[1:])
