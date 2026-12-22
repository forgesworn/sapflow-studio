"""Private rehearsal packages. No upload, developer signing identity or installer."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import tomllib
import zipfile

from studio_licences import HERE, LINUX, MAC, ROOT, WINDOWS, collect, digest, output

TARGET = ROOT / "target"
GUIDES = ("LIVE-CONTROLS.md", "AUDIO-DESK.md", "REPAIR.md", "SECONDARY.md")
APP = "Sapflow Studio.app"
BINARY = "sapflow-studio"
META = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]
VERSION = META["version"]
BUILD = META["metadata"]["studio"]["build"]
BUNDLE_ID = META["metadata"]["studio"]["bundle-id"]
WINDOWS_DLLS = set("""
advapi32 bcrypt bcryptprimitives combase crypt32 dwmapi gdi32 imm32 kernel32 mf mfplat
mfreadwrite mmdevapi msvcrt ntdll ole32 oleaut32 opengl32 propsys rpcrt4 secur32 shell32
shlwapi uiautomationcore user32 userenv uxtheme ws2_32 api-ms-win-core-synch-l1-2-0
api-ms-win-core-winrt-error-l1-1-0 api-ms-win-core-path-l1-1-0
""".split())


def run(*args):
    subprocess.run(args, cwd=ROOT, check=True, stdout=sys.stderr)


def fingerprint():
    paths = [ROOT / "Cargo.toml", ROOT / "Cargo.lock", HERE / "icon.swift",
             HERE / "studio_package.py", HERE / "studio_licences.py",
             HERE / "check-upgrade.rs", HERE / "studio-0.14.show.json"]
    paths.extend(ROOT / name for name in GUIDES)
    for root in [ROOT / "crates", ROOT / "src"]:
        paths.extend(p for p in root.rglob("*") if p.suffix in (".rs", ".h", ".c", ".m", ".inc")
                     or p.name == "Cargo.toml")
    paths.extend(p for p in (HERE / "licences").iterdir() if p.suffix in (".json", ".txt"))
    return {str(p.relative_to(ROOT)): digest(p) for p in sorted(paths)}


def source_id():
    return hashlib.sha256(json.dumps(fingerprint(), sort_keys=True).encode()).hexdigest()


def build(target, temp):
    cmd = ["cargo", "rustc", "--release", "--frozen", "--bin", BINARY, "-j3",
           "--message-format=json-render-diagnostics"]
    release = TARGET / "release"
    if target != MAC:
        cmd.extend(["--target", target])
        release = TARGET / target / "release"
    if target == WINDOWS:
        libs = temp / "runtime"
        libs.mkdir()
        cmd.extend(["--", "-L", f"native={libs}"])
        # Search static archives first even when a native build script requests
        # -lstdc++ ahead of our final linker options. Never ship toolchain DLLs.
        for name in ("libstdc++.a", "libwinpthread.a", "libgcc.a", "libgcc_eh.a"):
            path = Path(output("x86_64-w64-mingw32-g++", "-print-file-name=" + name))
            if not path.is_absolute() or not path.is_file():
                raise ValueError(f"Missing MinGW static runtime {name}")
            (libs / name).symlink_to(path)
        cmd += ["-C", "link-arg=-Wl,--no-insert-timestamp",
                "-C", "link-arg=-static", "-C", "link-arg=-static-libgcc",
                "-C", "link-arg=-static-libstdc++", "-C", "link-arg=-lwinpthread"]
    compiled = set()
    core = []
    for line in output(*cmd).splitlines():
        event = json.loads(line)
        if event["reason"] == "compiler-artifact":
            compiled.add(event["package_id"])
            if event["target"]["name"] == "studio_core":
                core.extend(Path(f) for f in event["filenames"] if f.endswith(".rlib"))
    library, = core
    check_upgrade(target, temp, library)
    return release / (BINARY + (".exe" if target == WINDOWS else "")), compiled


def check_upgrade(target, temp, library):
    test = temp / ("upgrade.exe" if target == WINDOWS else "upgrade")
    flags = ["-C", "linker=x86_64-w64-mingw32-gcc"] if target == WINDOWS else []
    run("rustc", "--edition=2024", "--target", target, *flags, HERE / "check-upgrade.rs",
        "--extern", f"studio_core={library}", "-L", f"dependency={library.parent}",
        "-L", f"dependency={TARGET / 'release/deps'}", "-o", test)
    if output("rustc", "--print", "host-tuple") == target:
        run(test, temp)
        print("Previous show round trip passed", file=sys.stderr)
    else:
        print("Cross-target show check compiled only", file=sys.stderr)


def imports(target, binary):
    if target == WINDOWS:
        report = output("x86_64-w64-mingw32-objdump", "-p", binary)
        names = set(re.findall(r"dll name:\s+(\S+)", report.lower()))
        extra = names - {name + ".dll" for name in WINDOWS_DLLS}
        if "pei-x86-64" not in report or extra or "uiautomationcore.dll" not in names:
            raise ValueError(f"Unexpected Windows executable or imports {extra}")
    elif target == MAC:
        names = {line.strip().split(" (compatibility")[0]
                 for line in output("otool", "-L", binary).splitlines()[1:]}
        if output("lipo", "-archs", binary) != "arm64" or not names or any(
                not n.startswith(("/System/Library/", "/usr/lib/")) for n in names):
            raise ValueError(f"Unexpected macOS executable or imports {names}")
    else:
        names = set(re.findall(r"\(NEEDED\).*?\[(.+?)\]", output("readelf", "-d", binary)))
        if ("AArch64" not in output("readelf", "-h", binary) or not names
                or "not found" in output("ldd", binary)):
            raise ValueError(f"Unexpected Linux executable or unresolved imports {names}")
    return sorted(names)


def platform_details(target, binary, temp):
    if target == WINDOWS:
        return dict(toolchain=output("x86_64-w64-mingw32-g++", "--version").splitlines()[0],
                    static_runtime_sha256={p.name: digest(p) for p in sorted((temp / "runtime").iterdir())})
    if target == MAC:
        return dict(sdk=output("xcrun", "--show-sdk-version"))
    versions = re.findall(r"\bGLIBC_(\d+)\.(\d+)", output("readelf", "--version-info", binary))
    major, minor = max((int(a), int(b)) for a, b in versions)
    return dict(glibc_symbols_through=f"{major}.{minor}")


def info():
    return dict(
        CFBundleExecutable=BINARY,
        CFBundleIdentifier=BUNDLE_ID,
        CFBundleName="Sapflow Studio",
        CFBundlePackageType="APPL",
        CFBundleIconFile="Studio.icns",
        CFBundleVersion=str(BUILD),
        CFBundleShortVersionString=VERSION.split("-")[0],
        StudioCandidateVersion=VERSION,
        NSCameraUseContinuityCameraDeviceType=True,
        NSCameraUsageDescription="Preview your camera, record video and optionally send it to a server you select.",
        NSMicrophoneUsageDescription="Check levels, record sound and optionally include it in a stream to a server you select.",
        NSHighResolutionCapable=True,
    )


def mac_bundle(temp, app):
    contents = app / "Contents"
    path = contents / "Info.plist"
    path.write_bytes(plistlib.dumps(info()))
    icon = temp / "Studio.iconset"
    icon.mkdir()
    run("swift", HERE / "icon.swift", icon)
    run("iconutil", "--convert", "icns", icon, "--output", contents / "Resources/Studio.icns")
    run("plutil", "-lint", path)
    run("codesign", "--force", "--sign", "-", "--timestamp=none", app)
    run("codesign", "--verify", "--strict", app)


def operator_guides(assets):
    folder = assets / "Guides"
    folder.mkdir()
    checksums = {}
    for name in GUIDES:
        source = ROOT / name
        if not source.is_file() or source.is_symlink():
            raise ValueError(f"Missing operator guide {name}")
        dest = folder / name
        shutil.copyfile(source, dest)
        checksums[name] = digest(dest)
    return checksums


def prepare(target, temp, dest):
    before = source_id()
    executable, compiled = build(target, temp)
    folder = dest / (APP if target == MAC else "Sapflow Studio")
    assets = folder / "Contents/Resources" if target == MAC else folder
    binary = (folder / "Contents/MacOS" if target == MAC else folder) / executable.name
    assets.mkdir(parents=True)
    binary.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(executable, binary)
    binary.chmod(0o755)
    packages = collect(assets, target, compiled)
    inventory = dict(product="Sapflow Studio", version=VERSION, build=BUILD,
                     target=target, source_sha256=before, cargo_lock_sha256=digest(ROOT / "Cargo.lock"),
                     operator_guides=operator_guides(assets),
                     compiler=output("rustc", "--version"), direct_imports=imports(target, binary),
                     platform=platform_details(target, binary, temp), cargo_runtime=packages)
    (assets / "inventory.json").write_text(json.dumps(inventory, indent=2, sort_keys=True) + "\n")
    instructions = {
        MAC: "This Apple Silicon application is locally ad hoc signed. It has no notarisation.",
        LINUX: ("Run ./sapflow-studio on ARM64 Linux with ALSA, Mesa or OpenGL and X11 or Wayland. "
                "The X11 desktop needs libxkbcommon-x11.so.0. "
                f"This build imports glibc symbols through {inventory['platform'].get('glibc_symbols_through')}."),
        WINDOWS: "Run sapflow-studio.exe on 64-bit Windows with Media Foundation. This build is unsigned."
    }
    (assets / "READ ME.txt").write_text(
        f"Sapflow Studio {VERSION}, build {BUILD}. Private rehearsal only.\n"
        f"{instructions[target]}\n"
        "Keep the previous version and recordings separate. Test with a copy of your show.\n"
        "Start with Guides/LIVE-CONTROLS.md for sound, picture and safety checks.\n"
        "See inventory.json for the frozen Cargo runtime graph, direct system imports and notices.\n"
        "THIRD_PARTY_NOTICES.txt includes fmp4-kit, mpegts-kit, bitstream-kit and MPL 2.0 for Symphonia.\n"
        "Codec sources contains the unmodified .crate archives. Open these with tar -xzf.\n"
        + ("" if target == MAC else
           "This build uses OpenH264 built from source. The Rust port of FDK AAC is a Third-Party "
           "Modified Version of the Fraunhofer FDK AAC Codec Library for Android. "
           "See LICENSE.txt and README.md in the fdk-aac-rs source archive.\n"))
    if target == MAC:
        mac_bundle(temp, folder)
    if source_id() != before:
        raise ValueError("Source changed during packaging. Rebuild from a stable revision.")
    print(f"{target} {before} {len(packages)} external runtime packages", file=sys.stderr)
    return folder, binary


def pack(folder, binary, archive):
    hashes = {}
    with zipfile.ZipFile(archive, "x") as out:
        for path in sorted(folder.rglob("*")):
            if path.is_symlink():
                raise ValueError(f"Unexpected link in package {path}")
            if path.is_dir():
                continue
            name = path.relative_to(folder.parent).as_posix()
            if any(part.startswith(".") for part in name.split("/")):
                raise ValueError(f"Unexpected hidden file {name}")
            member = zipfile.ZipInfo(name)  # fixed 1980 timestamp
            member.create_system = 3
            member.external_attr = (0o100755 if path == binary else 0o100644) << 16
            if path.suffix != ".crate":
                member.compress_type = zipfile.ZIP_DEFLATED
            hashes[name] = digest(path)
            out.writestr(member, path.read_bytes())
    with zipfile.ZipFile(archive) as check:
        if check.namelist() != list(hashes):
            raise ValueError("Archive layout changed")
        for name, expected in hashes.items():
            if hashlib.sha256(check.read(name)).hexdigest() != expected:
                raise ValueError(f"Archive content mismatch {name}")


def archive_name(target):
    return f"Studio-{VERSION}-build{BUILD}-{target}.local.zip"


def smoke_test(archive, target, temp):
    """Start only the generated workflow chooser from the newly built archive."""
    if output("rustc", "--print", "host-tuple") != target:
        raise ValueError("The generated launch check needs a native desktop")
    extracted = temp / "extracted"
    with zipfile.ZipFile(archive) as package:
        package.extractall(extracted)
    if target == MAC:
        app = extracted / APP
        binary = app / "Contents/MacOS" / BINARY
        binary.chmod(0o755)
        run("codesign", "--verify", "--strict", app)
    else:
        binary = extracted / "Sapflow Studio" / BINARY
        binary.chmod(0o755)
    png = temp / "demo.png"
    env = {k: v for k, v in os.environ.items() if not k.startswith("STUDIO_")}
    env.update(STUDIO_DEMO_SCREENSHOT=str(png), STUDIO_DEMO_VIEWPORT="short", STUDIO_DEMO_START="1")
    subprocess.run([binary], cwd=extracted, env=env, check=True, timeout=20)
    with png.open("rb") as screenshot:
        header = screenshot.read(24)
    width, height = struct.unpack(">II", header[16:])
    if not header.startswith(b"\x89PNG\r\n\x1a\n") or width < 930 or height < 580:
        raise ValueError("Missing or undersized generated session chooser")
    print(f"Generated session chooser {width} x {height}", file=sys.stderr)


def package(target, dest, repeat, smoke=False):
    if dest.exists() or dest.is_symlink():
        raise FileExistsError(f"Refusing to replace {dest}")
    with tempfile.TemporaryDirectory(dir=TARGET) as directory:
        temp = Path(directory)
        for attempt in range(2 if repeat else 1):
            stage = temp / str(attempt)
            stage.mkdir()
            folder, binary = prepare(target, stage, stage)
            path = stage / archive_name(target)
            pack(folder, binary, path)
            if attempt and digest(path) != digest(first):
                with zipfile.ZipFile(first) as a, zipfile.ZipFile(path) as b:
                    different = [name for name in a.namelist()
                                 if name not in b.namelist() or a.read(name) != b.read(name)]
                raise ValueError(f"Rebuilt archive differs {different}")
            first = path
        if smoke:
            smoke_test(first, target, temp)
        # Retain only a complete verified ZIP. The private output must be on
        # the same filesystem. Hard linking also prevents a replacement race.
        first.chmod(0o600)
        os.link(first, dest)
    print(f"{digest(dest)}  {dest}")


def compare_upgrade(old, new):
    for key in ["CFBundleIdentifier", "CFBundleExecutable", "CFBundlePackageType"]:
        if old[key] != new[key]:
            raise ValueError(f"Application identity changed at {key}")
    for key in ["CFBundleVersion", "CFBundleShortVersionString"]:
        if tuple(map(int, old[key].split("."))) >= tuple(map(int, new[key].split("."))):
            raise ValueError(f"Upgrade must increase {key}")
    for key in ["NSCameraUsageDescription", "NSMicrophoneUsageDescription",
                "NSCameraUseContinuityCameraDeviceType"]:
        if not new.get(key):
            raise ValueError(f"Missing permission description {key}")


def read_bundle(path):
    with zipfile.ZipFile(path) as archive:
        plist = plistlib.loads(archive.read(f"{APP}/Contents/Info.plist"))
        binary = archive.getinfo(f"{APP}/Contents/MacOS/{plist['CFBundleExecutable']}")
        if binary.file_size == 0 or not binary.external_attr >> 16 & 0o111:
            raise ValueError("Missing executable or mode")
        return plist


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("bundle", help="Create the local macOS preview application")
    commands.add_parser("fingerprint", help="Print the exact build input fingerprint")
    upgrade = commands.add_parser("upgrade", help="Check macOS upgrade metadata without installing")
    upgrade.add_argument("previous", type=Path)
    upgrade.add_argument("candidate", type=Path, nargs="?")
    archive = commands.add_parser("archive", help="Create a private candidate ZIP")
    archive.add_argument("target", choices=[MAC, LINUX, WINDOWS])
    archive.add_argument("--repeat", action="store_true", help="Re-stage twice and require identical ZIPs")
    archive.add_argument("--smoke", action="store_true", help="Launch a generated demo on the build host")
    archive.add_argument("--output", type=Path, default=TARGET, help="Existing directory on target volume")
    args = parser.parse_args()
    if args.command == "fingerprint":
        print(source_id())
    elif args.command == "upgrade":
        old = read_bundle(args.previous)
        new = read_bundle(args.candidate) if args.candidate else info()
        compare_upgrade(old, new)
        if new != info():
            raise ValueError("Candidate does not match current Studio metadata")
        print(f"Compatible bundle metadata {old['CFBundleVersion']} to {new['CFBundleVersion']}")
    else:
        TARGET.mkdir(exist_ok=True)
        if args.command == "bundle":
            with tempfile.TemporaryDirectory(dir=TARGET) as stage:
                folder, _ = prepare(MAC, Path(stage), Path(stage))
                out = Path(tempfile.mkdtemp(dir=TARGET, prefix="preview.")) / APP
                folder.rename(out)
                print(out)
        else:
            package(args.target, args.output / archive_name(args.target), args.repeat, args.smoke)


if __name__ == "__main__":
    main()
