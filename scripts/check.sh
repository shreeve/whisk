#!/bin/bash
# Run every check: scripts/check.sh [OTHER-MAC]
#
# The app's checks need macOS 27 and its SDK. With the SSH name of another
# Mac, also copy and sync there, in a new folder that is removed afterwards.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --check
cargo clippy --locked --release --all-targets -- -D warnings
cargo test --locked --release
if [[ "$(uname)" == Darwin ]]; then
    macos/Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors
    macos/Scripts/test-volume.sh
    if [[ -n "${1:-}" ]]; then WHISK_TEST_PEER="$1" macos/Scripts/test-peer.sh; fi
fi
echo "Everything passed."
