"""Produce disposable Studio review images from generated inputs only."""
import os
from pathlib import Path
import struct
import subprocess
import sys


SCREENS = ("MAIN START GIG MIX RECALL CARDS SETUP CAMERA LONG OUTPUT LEVELS REPAIR ADD "
           "NEW CONNECT CLEAR EXIT").split()
CAMERA = {"GIG", "MIX", "RECALL", "CARDS", "SETUP", "CAMERA", "LONG", "OUTPUT"}


def capture(studio, folder):
    folder.mkdir(mode=0o700)
    base = {k: v for k, v in os.environ.items() if not k.startswith("STUDIO_")}
    for size in ("short", "wide"):
        for view in SCREENS:
            path = folder / f"{size}{view}.png"
            env = dict(base, STUDIO_DEMO_SCREENSHOT=str(path), STUDIO_DEMO_VIEWPORT=size)
            env["STUDIO_DEMO_" + view] = "1"
            if view in CAMERA:
                env["STUDIO_DEMO_CAMERA"] = "1"
            if view == "RECALL":
                env["STUDIO_DEMO_MIX"] = "1"
            subprocess.run([studio], env=env, timeout=15, check=True)
            with path.open("rb") as img:
                header = img.read(24)
            width, height = struct.unpack(">II", header[16:])
            if not header.startswith(b"\x89PNG\r\n\x1a\n") or width < 930 or height < 580:
                raise RuntimeError(f"Review surface too small at {view}")
            print(view, size, width, height, flush=True)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("Usage: check-desks.py STUDIO NEW_FOLDER")
    capture(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve())
