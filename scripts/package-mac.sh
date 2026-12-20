#!/bin/sh
# Create a local, ad-hoc signed preview. No installer, signing identity or upload.
set -eu
cd "$(dirname "$0")/.."
cargo build --release --locked --bin sapflow-studio -j 3
out=$(mktemp -d "$PWD/target/preview.XXXXXXXX")
app="$out/Sapflow Studio.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$out/Studio.iconset"
swift scripts/icon.swift "$out/Studio.iconset"
iconutil --convert icns "$out/Studio.iconset" --output "$app/Contents/Resources/Studio.icns"
rm -r "$out/Studio.iconset"
cp target/release/sapflow-studio "$app/Contents/MacOS/"
cp scripts/licences/fmp4-kit-LICENSE.txt "$app/Contents/Resources/"
cat >"$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>sapflow-studio</string>
    <key>CFBundleIdentifier</key><string>studio.sapflow.rehearsal</string>
    <key>CFBundleName</key><string>Sapflow Studio</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleIconFile</key><string>Studio.icns</string>
    <key>CFBundleVersion</key><string>16</string>
    <key>CFBundleShortVersionString</key><string>0.14.0</string>
    <key>NSCameraUseContinuityCameraDeviceType</key><true/>
    <key>NSCameraUsageDescription</key><string>Preview your camera, record video and optionally send it to a server you select.</string>
    <key>NSMicrophoneUsageDescription</key><string>Check levels, record sound and optionally include it in a stream to a server you select.</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist" >&2
codesign --force --sign - "$app"
codesign --verify --strict "$app"
printf '%s\n' "$app"
