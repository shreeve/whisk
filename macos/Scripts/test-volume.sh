#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
source Scripts/build-whisk.sh
scratch=$(mktemp -d "${TMPDIR:-/private/tmp}/pairsync-volume.XXXXXXXX")
scratch=$(cd "$scratch" && pwd -P)
export PAIRSYNC_TEST_VOLUME="$scratch/test-volume"
cleanup() {
    if mount | grep -Fq " on $PAIRSYNC_TEST_VOLUME ("; then
        diskutil eject "$PAIRSYNC_TEST_VOLUME" || return 1
    fi
    rm -f "$scratch/fixture.dmg"
    rmdir "$PAIRSYNC_TEST_VOLUME" 2>/dev/null || true
    rmdir "$scratch"
}
trap cleanup EXIT
hdiutil create -quiet -size 256m -fs APFS -volname PairSyncFixture "$scratch/fixture.dmg"
hdiutil attach -quiet -owners on -nobrowse -mountpoint "$PAIRSYNC_TEST_VOLUME" "$scratch/fixture.dmg"
swift test -c release -Xswiftc -warnings-as-errors -Xswiftc "-D$whisk_stamp" --filter VolumeTests
Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors --filter WhiskJobTests.testUploadAndInspectOnSeparateVolume
