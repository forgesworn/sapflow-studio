"""Collect the private preview's unmodified codec sources and notices offline."""
import hashlib
import os
from pathlib import Path
import shutil
import sys
import tarfile
import tomllib


def collect(folder):
    home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    lock = Path(__file__).resolve().parents[1] / "Cargo.lock"
    packages = tomllib.loads(lock.read_text())["package"]
    codecs = [p for p in packages if p["name"].startswith(("fdk-aac-rs", "openh264", "symphonia-"))]
    names = {p["name"] for p in codecs}
    assert {"fdk-aac-rs", "fdk-aac-rs-aacenc", "openh264", "openh264-sys2",
            "symphonia-codec-aac", "symphonia-core"} <= names
    sources = []
    for package in codecs:
        name = f"{package['name']}-{package['version']}.crate"
        files = (home / "registry/cache").glob(f"*/{name}")
        source = next((p for p in files if hashlib.sha256(p.read_bytes()).hexdigest() == package["checksum"]), None)
        if not source:
            raise SystemExit(f"Missing matching source for {name}. Fetch the locked dependencies first.")
        sources.append(source)
    folder.mkdir(mode=0o700)
    for source in sources:
        shutil.copyfile(source, folder / source.name)
    for crate, path, title in [("fdk-aac-rs-", "LICENSE.txt", "FDK-AAC-LICENSE.txt"),
                               ("fdk-aac-rs-", "README.md", "FDK-AAC-README.md"),
                               ("openh264-sys2-", "upstream/LICENSE", "OpenH264-LICENSE.txt")]:
        source = next(s for s in sources if s.stem.startswith(crate) and s.stem[len(crate)].isdigit())
        with tarfile.open(source, "r:gz") as archive:
            with archive.extractfile(f"{source.stem}/{path}") as notice:
                (folder / title).write_bytes(notice.read())
    for notice in ("MPL-2.0.txt", "fmp4-kit-LICENSE.txt"):
        shutil.copyfile(Path(__file__).with_name("licences") / notice, folder / notice)
    (folder / "README.txt").write_text(
        "These are the exact codec source archives used for this private preview.\n"
        "Each .crate file is a gzip-compressed tar archive. Extract with tar -xzf followed by its name.\n"
        "Sapflow includes fmp4-kit, mpegts-kit and bitstream-kit under the same MIT licence. See fmp4-kit-LICENSE.txt.\n"
        "All platforms use Symphonia for the optional viewer sound check. The unmodified source code\n"
        "is here in symphonia-core and symphonia-codec-aac archives under MPL 2.0. See MPL-2.0.txt.\n"
        "Linux and Windows also use the following encoders.\n"
        "The Rust port of FDK AAC is a Third-Party Modified Version of the Fraunhofer FDK AAC Codec Library for Android.\n"
        "See FDK-AAC-README.md for its changes. Studio uses unmodified copies of the listed crates.\n"
        "OpenH264 is built from source in openh264-sys2.\n", encoding="utf-8")
    print(f"Verified {len(sources)} source archives against Cargo.lock")


if __name__ == "__main__":
    collect(Path(sys.argv[1]))
