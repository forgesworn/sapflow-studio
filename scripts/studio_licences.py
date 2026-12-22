"""Build a per-target runtime inventory from the frozen Cargo graph and cache."""
from collections import defaultdict
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tarfile
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
LICENCES = HERE / "licences"
MAC = "aarch64-apple-darwin"
LINUX = "aarch64-unknown-linux-gnu"
WINDOWS = "x86_64-pc-windows-gnu"
CODECS = ("symphonia-", "fdk-aac-rs", "openh264")


def output(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def digest(path):
    with path.open("rb") as reader:
        return hashlib.file_digest(reader, "sha256").hexdigest()


def graph(target):
    tree = output("cargo", "tree", "--frozen", "-p", "sapflow-studio", "--target", target,
                  "--prefix", "none", "--edges", "normal,no-proc-macro", "--format", "{p}")
    keys = {tuple(line.split()[:2]) for line in tree.splitlines()}
    metadata = json.loads(output("cargo", "metadata", "--format-version", "1",
                                 "--frozen", "--filter-platform", target))
    remaining = keys.copy()
    runtime = []
    for package in metadata["packages"]:
        key = (package["name"], "v" + package["version"])
        if key in keys:
            remaining.remove(key)  # Also reject ambiguous name/version pairs.
            if package["source"]:
                runtime.append(package)
            elif package["id"] not in metadata["workspace_members"]:
                raise ValueError(f"Untracked path dependency {key}")
    if remaining:
        raise ValueError(f"Missing runtime dependencies {remaining}")
    return sorted(runtime, key=lambda p: (p["name"], p["version"]))


def is_notice(name, path, licence_file):
    return (path.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "AUTHORS"))
            or (name == "epaint_default_fonts" and path.suffix == ".txt")
            or (name == "openh264" and str(path) == "README.md")
            or str(path) == licence_file)


def registry_notices(package, checksum, sources):
    manifest = Path(package["manifest_path"])
    crate = manifest.parents[0].name
    archive = manifest.parents[3] / "cache" / manifest.parents[1].name / (crate + ".crate")
    if digest(archive) != checksum:
        raise ValueError(f"Archive checksum mismatch for {crate}")
    name = package["name"]
    if name.startswith(CODECS):
        shutil.copyfile(archive, sources / archive.name)
    with tarfile.open(archive, "r:gz") as files:
        for member in files:
            if member.isfile():
                path = Path(member.name).relative_to(crate)
                if is_notice(name, path, package["license_file"]):
                    yield str(path), files.extractfile(member).read()


def git_notices(package):
    root = Path(package["manifest_path"]).parent
    revision = package["source"].rsplit("#", 1)[1]
    if output("git", "-C", root, "rev-parse", "HEAD") != revision:
        raise ValueError(f"Unexpected revision for {package['name']}")
    if output("git", "-C", root, "status", "--porcelain", "--untracked-files=no"):
        raise ValueError(f"Modified tracked sources for {package['name']}")
    for folder in (root, root.parents[1]):
        licence = folder / "LICENSE"
        if licence.is_file():
            yield "LICENSE", licence.read_bytes()
            return


def standard_notices(target, add):
    rust = Path(output("rustc", "--print", "sysroot")) / "share/doc/rust"
    for path in sorted((rust / "licenses").glob("*.txt")):
        add("Rust and standard licence texts", path.name, path.read_bytes())
    if target == WINDOWS:
        for path in ("doc/gcc-mingw-w64-x86-64-posix/copyright",
                     "doc/mingw-w64-common/copyright", "common-licenses/GPL-3"):
            add("MinGW runtime", path, (Path("/usr/share") / path).read_bytes())
    return rust / "COPYRIGHT-library.html"


def collect(folder, target, compiled):
    """Copy verified codec sources and group verbatim notices by their SHA-256."""
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    locked = {(p["name"], p["version"], p["source"]): p for p in lock["package"] if "source" in p}
    supplements = json.loads((LICENCES / "supplements.json").read_text())
    packages, missing = [], []
    texts, owners = {}, defaultdict(list)
    sources = folder / "Codec sources"
    sources.mkdir()

    def add(title, label, text):
        if not text.strip() or b"\0" in text:
            raise ValueError(f"Invalid notice {title} {label}")
        sha = hashlib.sha256(text).hexdigest()
        texts[sha] = text
        owners[sha].append(f"{title} ({label})")
        return sha

    for package in graph(target):
        if package["id"] not in compiled:
            raise ValueError(f"Runtime package missing from Cargo build {package['name']}")
        entry = {k: package[k] for k in ["name", "version", "source", "license", "license_file"]}
        name, version, source = entry["name"], entry["version"], entry["source"]
        title = f"{name} {version}"
        pinned = locked[name, version, source]
        if source.startswith("git+"):
            docs = git_notices(package)
        else:
            entry["checksum"] = pinned["checksum"]
            docs = registry_notices(package, pinned["checksum"], sources)
        notices = {label: add(title, label, text) for label, text in docs}
        if title in supplements:
            item = supplements[title]
            data = (LICENCES / item["file"]).read_bytes()
            if add(title, item["source"], data) != item["sha256"]:
                raise ValueError(f"Incorrect supplement for {title}")
            notices[item["source"]] = item["sha256"]
        if not notices or not (entry["license"] or entry["license_file"]):
            missing.append(title)
        entry["notices"] = notices
        packages.append(entry)
    if missing:
        raise ValueError(f"Missing notices or licence declarations for {missing}")
    names = {p["name"] for p in packages}
    portable = {"openh264", "openh264-sys2", "fdk-aac-rs", "fdk-aac-rs-aacenc"}
    required = {"symphonia-core", "symphonia-codec-aac", "accesskit",
                {WINDOWS: "accesskit_windows", MAC: "accesskit_macos", LINUX: "accesskit_unix"}[target]}
    if not required <= names or names & portable != (set() if target == MAC else portable):
        raise ValueError("Unexpected target runtime graph")
    for notice in ("fmp4-kit-LICENSE.txt", "MPL-2.0.txt"):
        add("Bundled fmp4-kit, mpegts-kit, bitstream-kit and Symphonia", notice, (LICENCES / notice).read_bytes())
    shutil.copyfile(standard_notices(target, add), folder / "Rust-library-COPYRIGHT.html")
    with (folder / "THIRD_PARTY_NOTICES.txt").open("wb") as out:
        for sha, text in texts.items():
            out.write(("\n\nSHA-256 " + sha + "\n" + "\n".join(sorted(owners[sha])) + "\n\n").encode())
            out.write(text)
    return packages
