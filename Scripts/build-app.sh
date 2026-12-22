#!/bin/bash
# Build and verify a local app by default. Only --notarize submits software to Apple.
set -euo pipefail

usage() {
    echo "Usage: $0 [--dmg [--notarize]]" >&2
    exit 2
}

make_dmg=false
notarize=false
for option in "$@"; do
    case "$option" in
        --dmg) make_dmg=true ;;
        --notarize) notarize=true ;;
        *) usage ;;
    esac
done

identity="${CODESIGN_IDENTITY:--}"
if $notarize; then
    $make_dmg || usage
    if [[ "$identity" == - || -z "${NOTARY_PROFILE:-}" ]]; then
        echo "Set CODESIGN_IDENTITY and NOTARY_PROFILE for notarization." >&2
        exit 2
    fi
fi

notarize_archive() {
    local archive="$1" receipt="$stage/notary.plist" submission verdict
    echo "Submitting $(basename "$archive") to Apple and waiting for review"
    xcrun notarytool submit "$archive" --keychain-profile "$NOTARY_PROFILE" \
        --wait --output-format plist > "$receipt"
    submission=$(plutil -extract id raw "$receipt")
    verdict=$(plutil -extract status raw "$receipt")
    echo "Notarization $submission — $verdict"
    if [[ "$verdict" != Accepted ]]; then
        xcrun notarytool log "$submission" --keychain-profile "$NOTARY_PROFILE" >&2
        exit 1
    fi
}

cd "$(dirname "$0")/.."
plutil -lint Resources/Info.plist
version=$(plutil -extract CFBundleShortVersionString raw Resources/Info.plist)
if ! $notarize; then version="$version-dev"; fi
# Link the native library and bundle the matching remote helper.
source Scripts/build-whisk.sh
echo "Building PairSync $version for Apple Silicon"
swift build -c release --arch arm64 -Xswiftc -warnings-as-errors -Xswiftc "-D$whisk_stamp" \
    -Xlinker -rpath -Xlinker '@executable_path/../Frameworks'
bin=$(swift build -c release --arch arm64 --show-bin-path)
[[ "$(lipo -archs "$bin/PairSync")" == arm64 ]] || { echo "Expected an arm64 executable." >&2; exit 1; }

# Don't replace a working bundle if a build, signature or image fails validation.
mkdir -p dist
stage=$(mktemp -d "$PWD/dist/.build.XXXXXXXX")
app="$stage/PairSync.app"
published=false
mounted=false
cleanup() {
    if $mounted; then diskutil eject "$stage/mount"; fi
    if ! $published && [[ -e "$stage/previous.app" ]]; then
        # Keep the staging directory if restoration itself fails.
        if [[ -e dist/PairSync.app ]]; then mv dist/PairSync.app "$stage/rejected.app"; fi
        mv "$stage/previous.app" dist/PairSync.app
    fi
    rm -r "$stage"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$app/Contents/Frameworks"
cp "$bin/PairSync" "$app/Contents/MacOS/"
cp "$helper" "$app/Contents/MacOS/whisk"
cp Resources/Info.plist "$app/Contents/"
plutil -insert WhiskRevision -string "$whisk_revision" "$app/Contents/Info.plist"
plutil -insert WhiskHeaderSHA256 -string "$whisk_header_sha" "$app/Contents/Info.plist"
plutil -insert WhiskEngineProtocol -string "$engine_protocol" "$app/Contents/Info.plist"
cp Resources/AppIcon.icns "$app/Contents/Resources/"
# AppKit displays this resource below the version in the standard About panel.
# A source archive inside another checkout must not inherit its parent's ID.
if [[ -e .git ]] && revision=$(git rev-parse --verify --short=7 HEAD 2>/dev/null); then
    changes=$(git status --porcelain)
    if [[ -n "$changes" ]]; then revision="$revision (modified)"; fi
    plutil -insert PairSyncRevision -string "$revision" "$app/Contents/Info.plist"
    # Match the version label: 10-point system font and adaptive control text.
    cat > "$app/Contents/Resources/Credits.rtf" <<EOF
{\rtf1\ansi\cocoartf2908{\fonttbl{\f0\fnil .AppleSystemUIFont;}}
{\colortbl;\red0\green0\blue0;}
{\*\expandedcolortbl;\cssrgb\c0\c0\c0\c84706\cname controlTextColor;}
\qc\f0\fs20\cf1 Git commit $revision}
EOF
fi
if ! $notarize; then
    # Sparkle sorts 16d1 before 16, but ignores a hyphenated suffix.
    build=$(plutil -extract CFBundleVersion raw Resources/Info.plist)
    plutil -replace CFBundleVersion -string "${build}d1" "$app/Contents/Info.plist"
    plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
fi

# Embed only the Apple silicon runtime. PairSync runs outside the App Sandbox
# and uses Sparkle's in-process launcher and downloader, without XPC services.
sparkle=.build/artifacts/sparkle/Sparkle
framework="$app/Contents/Frameworks/Sparkle.framework"
ditto --arch arm64 "$sparkle/Sparkle.xcframework/macos-arm64_x86_64/Sparkle.framework" "$framework"
cp "$sparkle/LICENSE" "$app/Contents/Resources/Sparkle-LICENSE.txt"
for component in Headers PrivateHeaders Modules XPCServices; do
    rm -r "$framework/$component" "$framework/Versions/Current/$component"
done

sign_code() {
    if [[ "$identity" == - ]]; then
        codesign --force --sign - "$1"
    else
        codesign --force --options runtime --timestamp --sign "$identity" "$1"
    fi
}
sign_code "$framework/Versions/Current/Autoupdate"
sign_code "$framework/Versions/Current/Updater.app"
sign_code "$framework"
sign_code "$app/Contents/MacOS/whisk"
verify_helper "$app/Contents/MacOS/whisk"
sign_code "$app"
codesign --verify --deep --strict --verbose "$app"

if $notarize; then
    # The copy installed from the image must carry its own offline ticket.
    # Apple may already have a ticket for this exact signed executable.
    if xcrun stapler staple "$app" > "$stage/app-staple.log" 2>&1; then
        echo "Attached the existing app ticket"
    else
        archive="$stage/PairSync-$version.zip"
        ditto -c -k --keepParent "$app" "$archive"
        notarize_archive "$archive"
        xcrun stapler staple "$app"
    fi
    xcrun stapler validate "$app"
    codesign --verify --deep --strict "$app"
    syspolicy_check distribution "$app"
fi

if $make_dmg; then
    dmg="$stage/PairSync-$version.dmg"
    mkdir "$stage/image"
    ditto "$app" "$stage/image/PairSync.app"
    ln -s /Applications "$stage/image/Applications"
    diskutil image create from --volumeName PairSync --format UDZO "$stage/image" "$dmg"
    if [[ "$identity" != - ]]; then
        codesign --timestamp --sign "$identity" "$dmg"
        codesign --verify --strict "$dmg"
    fi
    if $notarize; then
        notarize_archive "$dmg"
        xcrun stapler staple "$dmg"
        xcrun stapler validate "$dmg"
        codesign --verify --strict "$dmg"
        spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
    fi
    hdiutil verify "$dmg"
    mkdir "$stage/mount"
    diskutil image attach --readOnly --nobrowse --mountPoint "$stage/mount" "$dmg"
    mounted=true
    codesign --verify --deep --strict --verbose "$stage/mount/PairSync.app"
    if $notarize; then
        xcrun stapler validate "$stage/mount/PairSync.app"
        syspolicy_check distribution "$stage/mount/PairSync.app"
    fi
    cmp "$app/Contents/MacOS/whisk" "$stage/mount/PairSync.app/Contents/MacOS/whisk"
    verify_helper "$stage/mount/PairSync.app/Contents/MacOS/whisk"
    cmp "$app/Contents/MacOS/PairSync" "$stage/mount/PairSync.app/Contents/MacOS/PairSync"
    [[ "$(readlink "$stage/mount/Applications")" == /Applications ]] || {
        echo "The image is missing its Applications link." >&2
        exit 1
    }
    diskutil eject "$stage/mount"
    mounted=false
fi

if [[ -e dist/PairSync.app ]]; then mv dist/PairSync.app "$stage/previous.app"; fi
mv "$app" dist/
if $make_dmg; then mv "$dmg" dist/; fi
published=true
if $make_dmg; then
    (cd dist && shasum -a 256 "PairSync-$version.dmg") > "$stage/checksum"
    mv "$stage/checksum" "dist/PairSync-$version.dmg.sha256"
    cat "dist/PairSync-$version.dmg.sha256"
fi
echo "Verified dist/PairSync.app ($version)"
