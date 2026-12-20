#!/bin/bash
# Generated stereo and programme changes over two private loopback feeds.
# Run on macOS with the audit-encoder build and two disposable paths.
set -euo pipefail
duration=${3:-92}
if [[ $# -lt 2 || $# -gt 3 || ! $duration =~ ^[1-9][0-9]{1,3}$ || $duration -lt 75 || $duration -gt 7200 || $(uname -s) != Darwin || ! -x $1 || ! -x $2 ]]; then
    echo "Usage on macOS: check-desk-gig.sh MOVIE_CHECK SAPFLOW [SECONDS 75..7200]" >&2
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
hdiutil create -size "$((768 + duration / 3))m" -fs APFS -volname StudioDesk -type SPARSE "$scratch/fixture" >/dev/null
mkdir "$mountpoint"
hdiutil attach -nobrowse -mountpoint "$mountpoint" "$scratch/fixture.sparseimage" >/dev/null
export STUDIO_CHECK_BACKUP="$mountpoint/copies"
mkdir "$STUDIO_CHECK_BACKUP"
export STUDIO_TEST_PICTURE_CLOCK=1 STUDIO_TEST_MUSIC=1
export STUDIO_AUDIT_AAC=1 STUDIO_TEST_DESK=1 STUDIO_TEST_RELAY_FAULT=1
# The day schedule alternates single cuts with further breaks on recovery.
if [[ ${STUDIO_TEST_FESTIVAL_SET:-} != 1 ]]; then export STUDIO_TEST_DRAIN_CUT=1; fi
python3 -B "$(dirname "$0")/check-gig.py" "$1" "$2" "$duration" --retained
