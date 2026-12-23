#!/bin/bash
set -euo pipefail
# Build the engine that the app links and carries. The app build and checks
# source this from macos/.
whisk_src=$(cd .. && pwd -P)
whisk_version=$(awk -F'"' '/^version = / {print $2; exit}' "$whisk_src/Cargo.toml")
[[ "$whisk_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Unexpected version in Cargo.toml." >&2; exit 1; }
whisk_target="$whisk_src/target"
export MACOSX_DEPLOYMENT_TARGET=27.0
cargo build --locked --release --lib --bin whisk-engine --bin whisk --manifest-path "$whisk_src/Cargo.toml" --target-dir "$whisk_target"
helper="$whisk_target/release/whisk-engine"
command_line="$whisk_target/release/whisk"
archive="$whisk_target/release/libwhisk.a"
whisk_header="$whisk_src/include/whisk.h"
whisk_header_sha=$(shasum -a 256 "$whisk_header" | cut -d' ' -f1)
whisk_revision=unknown
if [[ -e "$whisk_src/.git" ]]; then
    whisk_revision=$(git -C "$whisk_src" rev-parse --verify HEAD)
    if [[ -n "$(git -C "$whisk_src" status --porcelain)" ]]; then
        whisk_revision="$whisk_revision (modified)"
    fi
fi

# Query the Rust library. Never infer a private protocol revision
# from the package version or accept the helper as its own reference.
engine_protocol=$(
    probe=$(mktemp -d "${TMPDIR:-/tmp}/whisk-probe.XXXXXXXX")
    trap 'rm -rf "$probe"' EXIT
    search=(-L "dependency=$whisk_target/release/deps")
    # Cargo's separate build directory layout keeps each rlib in its own out/.
    for dir in "$whisk_target"/release/build/*/*/out; do
        if [[ -d "$dir" ]]; then search+=(-L "dependency=$dir"); fi
    done
    rustc --edition 2021 --extern "whisk=$whisk_target/release/libwhisk.rlib" \
        "${search[@]}" Scripts/whisk-protocol.rs -o "$probe/protocol" || exit 1
    "$probe/protocol" "$whisk_header"
)
verify_program() {
    [[ -n "$engine_protocol" && "$(lipo -archs "$1")" == arm64 &&
       "$("$1" --whisk-engine-protocol </dev/null)" == "$engine_protocol" ]] || {
        echo "Expected an arm64 program for $engine_protocol: $1" >&2
        exit 1
    }
}
verify_program "$helper"
verify_program "$command_line"
[[ "$("$command_line" --version)" == "whisk $whisk_version" ]] || { echo "Unexpected command version." >&2; exit 1; }
# Make the ID available to CWhisk, including direct SwiftPM test invocations.
[[ "$engine_protocol" =~ ^whisk/[0-9.]+/engine-[0-9]+$ ]] || exit 1
protocol_header="$whisk_target/release/whisk_protocol.h"
printf '#define WHISK_ENGINE_PROTOCOL "%s"\n' "$engine_protocol" > "$protocol_header.new"
if cmp -s "$protocol_header.new" "$protocol_header"; then
    rm "$protocol_header.new"
else
    mv "$protocol_header.new" "$protocol_header"
fi
# SwiftPM does not track changes to an archive supplied as an unsafe linker flag.
whisk_stamp="WHISK_$(shasum -a 256 "$archive" | cut -d' ' -f1)"
