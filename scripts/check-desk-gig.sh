#!/bin/bash
# Generated stereo and programme changes over two private loopback feeds.
# Run on macOS with the audit-encoder build and two disposable paths.
set -euo pipefail
if [[ $# != 2 || $(uname -s) != Darwin || ! -x $1 || ! -x $2 ]]; then
    echo "Usage on macOS: check-desk-gig.sh MOVIE_CHECK SAPFLOW" >&2
    exit 1
fi
umask 077
scratch=$(mktemp -d)
mountpoint="$scratch/spare"
function cleanup_desk_volume() {
    if /sbin/mount | grep -Fq "$mountpoint "; then
        hdiutil detach "$mountpoint" || return 1
    fi
    if [[ -d "$mountpoint" ]]; then rmdir "$mountpoint"; fi
    rm -f "$scratch/fixture.sparseimage"
    rmdir "$scratch"
}
trap cleanup_desk_volume EXIT
hdiutil create -size 768m -fs APFS -volname StudioDesk -type SPARSE "$scratch/fixture" >/dev/null
mkdir "$mountpoint"
hdiutil attach -nobrowse -mountpoint "$mountpoint" "$scratch/fixture.sparseimage" >/dev/null
export STUDIO_CHECK_BACKUP="$mountpoint/copies"
mkdir "$STUDIO_CHECK_BACKUP"
export STUDIO_AUDIT_AAC=1 STUDIO_TEST_DESK=1 STUDIO_TEST_RELAY_FAULT=1 STUDIO_TEST_DRAIN_CUT=1
python3 -B "$(dirname "$0")/check-gig.py" "$1" "$2" 92 --retained
