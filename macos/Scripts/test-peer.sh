#!/bin/bash
# Copy and sync between this Mac and another one: WHISK_TEST_PEER=host Scripts/test-peer.sh
set -euo pipefail
cd "$(dirname "$0")/.."
: "${WHISK_TEST_PEER:?Set WHISK_TEST_PEER to the other Mac.}"
source Scripts/build-whisk.sh
WHISK_TEST_ENGINE="$helper" swift test -c release -Xswiftc -warnings-as-errors -Xswiftc "-D$whisk_stamp" --filter PeerTests "$@"
