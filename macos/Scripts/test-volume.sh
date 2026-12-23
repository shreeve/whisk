#!/bin/bash
# Copy to another disk, a disk image that is removed afterwards.
set -euo pipefail
cd "$(dirname "$0")/.."
source Scripts/build-whisk.sh
scratch=$(mktemp -d "${TMPDIR:-/private/tmp}/whisk-volume.XXXXXXXX")
scratch=$(cd "$scratch" && pwd -P)
export WHISK_TEST_VOLUME="$scratch/test-volume"
cleanup() {
    if mount | grep -Fq " on $WHISK_TEST_VOLUME ("; then
        diskutil eject "$WHISK_TEST_VOLUME" || return 1
    fi
    rm -f "$scratch/fixture.dmg"
    rmdir "$WHISK_TEST_VOLUME" 2>/dev/null || true
    rmdir "$scratch"
}
trap cleanup EXIT
hdiutil create -quiet -size 256m -fs APFS -volname WhiskFixture "$scratch/fixture.dmg"
hdiutil attach -quiet -owners on -nobrowse -mountpoint "$WHISK_TEST_VOLUME" "$scratch/fixture.dmg"
swift test -c release -Xswiftc -warnings-as-errors -Xswiftc "-D$whisk_stamp" --filter EngineTests.testCopyToAnotherDisk
