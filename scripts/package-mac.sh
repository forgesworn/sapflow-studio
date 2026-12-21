#!/bin/sh
# Create a local, ad-hoc signed preview. No installer, signing identity or upload.
set -eu
cd "$(dirname "$0")/.."
exec python3 -B scripts/studio_package.py bundle
