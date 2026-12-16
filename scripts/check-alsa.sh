#!/bin/sh
# Disposable Linux container only. No host sound devices are required.
set -eu
cd "$(dirname "$0")/.."
test "$(uname)" = Linux
tmp=$(mktemp -d)
trap 'rm -f "$tmp/input.fifo" "$tmp/alsa.conf"; rmdir "$tmp"' EXIT
mkfifo "$tmp/input.fifo"
cat >"$tmp/alsa.conf" <<CONFIG
</usr/share/alsa/alsa.conf>
pcm.studio_fixture {
    type plug
    slave {
        pcm {
            type file
            file "/dev/null"
            infile "$tmp/input.fifo"
            format "raw"
            slave.pcm { type null }
        }
        channels 2
        rate 48000
        format FLOAT_LE
    }
    hint { show on description "Studio synthetic input" }
}
CONFIG
ALSA_CONFIG_PATH="$tmp/alsa.conf" STUDIO_AUDIO_PIPE="$tmp/input.fifo" \
    timeout 120 cargo test --locked -p studio-audio "$@" --test session alsa_virtual_pair -- --ignored --nocapture
