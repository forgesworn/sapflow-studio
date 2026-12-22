# Private Studio candidates

These builds are for local rehearsal. Keep the old archive, shows and recordings.
Extract each candidate into a separate directory. Open a **copy** of a previous
show, change the preview, choose **Save copy** and reopen both files. Before using
a venue, check both inputs again. Rehearse with generated material first.

Each archive includes four offline operator guides. Start with
`Guides/LIVE-CONTROLS.md`. On Mac choose **Show Package Contents** on the
app, then open `Contents/Resources/Guides`. The Linux and Windows packages
place `Guides` beside the executable. Each guide's digest appears in
`inventory.json`.

The root `Cargo.toml` supplies the version, build number and application identity.
The Mac bundle carries a numeric short version and a separate
`StudioCandidateVersion` including the prerelease suffix. The Mac signature is
ad hoc. The Windows build is unsigned. There is no installer, automatic upgrade,
upload or notarisation step.

## Build

Use Python 3.11+, Rust 1.94.1 with standard library copyright documentation, Git
and the existing workspace `target/`. Run from the Studio root. First populate
the target's locked Cargo cache on the corresponding build host. This is the
only step here that needs dependency downloads.

```sh
cargo fetch --locked --target aarch64-apple-darwin   # substitute the chosen target
python3 -B scripts/check-package.test.py
python3 -B scripts/studio_package.py fingerprint
```

On Apple Silicon use Xcode's compiler, Swift, iconutil and codesign. For a loose
preview app, run `./scripts/package-mac.sh`. To check a candidate archive and
compare it with an existing bundle, run the following on a logged-in desktop.

```sh
python3 -B scripts/studio_package.py archive aarch64-apple-darwin --repeat --smoke
python3 -B scripts/studio_package.py upgrade Studio.local.zip \
  target/Studio-0.16.0-rc.1-build18-aarch64-apple-darwin.local.zip
```

Use ARM64 Debian 13 with a C++ compiler, binutils, pkg-config, libasound2-dev,
linux-libc-dev and libxkbcommon-dev for Linux. The X11 launch check also needs
libxkbcommon-x11-0, libgl1, libgl1-mesa-dri, libxrandr2, libxi6, libxcursor1,
xauth and xvfb. A real desktop needs working OpenGL and a desktop file portal.
The inventory reports the newest glibc symbol version imported by this build.
Check it before moving to an older distribution.

```sh
LIBGL_ALWAYS_SOFTWARE=1 xvfb-run -a -s '-screen 0 1366x768x24' \
  python3 -B scripts/studio_package.py archive aarch64-unknown-linux-gnu --repeat --smoke
```

Cross-build Windows x86-64 on the same Debian host with
gcc-mingw-w64-x86-64-posix, g++-mingw-w64-x86-64-posix and NASM. Keep the
toolchain's copyright files installed. The package links the MinGW C++ runtime
statically and checks every direct DLL name against an explicit list.

```sh
rustup target add x86_64-pc-windows-gnu
cargo fetch --locked --target x86_64-pc-windows-gnu
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
python3 -B scripts/studio_package.py archive x86_64-pc-windows-gnu --repeat
```

## What the checks cover

* `archive` builds offline with `--frozen`, prepares a fresh directory, checks the
  executable architecture and imports, then reads each ZIP member back and
  compares its SHA-256 with the staged file. Output names include version,
  build and target. An existing destination is refused. Use `--output DIR` for
  an existing private directory on the same filesystem as `target/`.
* `--repeat` runs the whole packaging command twice in separate temporary folders
  and requires identical ZIP bytes. Cargo may reuse compiled files. To test a
  fresh application link in a disposable source copy, touch `src/main.rs`
  before each of two separate invocations with different output directories.
  Keep the toolchain, paths and dependency cache fixed. This checks repeatability
  on one host. Compare `fingerprint` before and after copying build inputs.
* `--smoke` extracts only the newly generated archive, rechecks the Mac signature
  where applicable and launches the generated session chooser. The application
  writes one temporary image and exits. The check requires a native desktop.
* Each build compiles `check-upgrade.rs` against its actual Studio core library.
  On native hosts it also executes the test. The input was saved with Studio
  0.14.0's core at `faea38c` by importing `fixtures/riverside.json`, selecting
  scene 2, taking it and adding Encore. The test checks the original bytes,
  layer order, visibility and programme selection before saving a new file.
  The Mac `upgrade` command separately checks bundle identity, versions, execution
  permissions and camera and microphone descriptions without installing anything.
* On Windows, verify launch on a native x64 desktop with Media Foundation and
  OpenGL. Open the fixture and check that Interview is on programme and Encore
  is in preview. Take Encore, save to a different file, then reopen both.
  Cross-compilation only checks that the test builds.
* `cargo test --release --locked --bin sapflow-studio accesskit` checks the
  accessibility tree, including populated text fields and password masking.
  Check real keyboard navigation and spoken output with the platform's screen
  reader before relying on it during a show.

## Inventory

Each package includes `inventory.json`, `THIRD_PARTY_NOTICES.txt`, the Rust
library copyright file and unmodified codec sources. In a Mac app these files
are under `Contents/Resources`. The inventory records the target's ordinary
Cargo dependencies for Studio, excluding development, build-only and procedural
macro edges. Every entry must appear in Cargo's build messages. It also lists
the executable's direct system imports. Runtime-loaded desktop extensions,
drivers and services depend on the machine.

The collector checks registry archives against `Cargo.lock`, the pinned Sapflow
checkout against Git, and supplementary notices against
`scripts/licences/supplements.json`. Where a crate omits the upstream text,
that file records the source of the supplementary terms. The dispatch and
hex-slice supplements use the standard MIT terms and identify the authors
listed in the crates.

Keep the notices and sources with the preview. Symphonia is used on all three
targets. Linux and Windows also include OpenH264 and the Rust port of FDK AAC.
Review the exact notices, codec terms and platform requirements before any
distribution. The generated inventory records build inputs and carries no
release approval.
