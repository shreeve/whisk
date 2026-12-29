#!/bin/bash
# Build and verify a local app by default. Only --notarize submits software to Apple.
set -euo pipefail

usage() {
    echo "Usage: $0 [--preview NUMBER | --notarize]" >&2
    exit 2
}

notarize=false
preview=1
case "${1:-}" in
    "") ;;
    --preview) [[ $# == 2 && "$2" =~ ^[1-9][0-9]*$ ]] || usage; preview="$2" ;;
    --notarize) [[ $# == 1 ]] || usage; notarize=true ;;
    *) usage ;;
esac

identity="${CODESIGN_IDENTITY:--}"
if $notarize && [[ "$identity" == - || -z "${NOTARY_PROFILE:-}" ]]; then
    echo "Set CODESIGN_IDENTITY and NOTARY_PROFILE for notarization." >&2
    exit 2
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
# Link the native library. Bundle the public command and the matching private helper.
source Scripts/build-whisk.sh
version="$whisk_version"
build="$whisk_version"
if ! $notarize; then
    version="$version-dev.$preview"
    # Sparkle sorts 1.2.3d1 before 1.2.3, but ignores a hyphenated suffix.
    build="${build}d$preview"
fi
echo "Building Whisk $version for Apple silicon"
swift build -c release --arch arm64 -Xswiftc -warnings-as-errors -Xswiftc "-D$whisk_stamp" \
    -Xlinker -rpath -Xlinker '@executable_path/../Frameworks'
bin=$(swift build -c release --arch arm64 --show-bin-path)
[[ "$(lipo -archs "$bin/WhiskApp")" == arm64 ]] || { echo "Expected an arm64 executable." >&2; exit 1; }

# Don't replace a working bundle if a build, signature or notarization fails validation.
dist="${WHISK_DIST:-$whisk_src/dist}"
mkdir -p "$dist"
stage=$(mktemp -d "$dist/.build.XXXXXXXX")
app="$stage/Whisk.app"
published=false
cleanup() {
    if ! $published && [[ -e "$stage/previous.app" ]]; then
        # Keep the staging directory if restoration itself fails.
        if [[ -e "$dist/Whisk.app" ]]; then mv "$dist/Whisk.app" "$stage/rejected.app"; fi
        mv "$stage/previous.app" "$dist/Whisk.app"
    fi
    rm -r "$stage"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$app/Contents/Frameworks"
# Whisk and whisk are one name on a standard Mac disk, so the app's own
# executable is WhiskApp. Homebrew links the public command from this path.
cp "$bin/WhiskApp" "$command_line" "$helper" "$app/Contents/MacOS/"
cp Resources/Info.plist "$app/Contents/"
plutil -replace CFBundleVersion -string "$build" "$app/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -insert WhiskRevision -string "$whisk_revision" "$app/Contents/Info.plist"
plutil -insert WhiskHeaderSHA256 -string "$whisk_header_sha" "$app/Contents/Info.plist"
plutil -insert WhiskEngineProtocol -string "$engine_protocol" "$app/Contents/Info.plist"
# Compile the white tile and transparent mark together. A bare mark gets
# an automatic gray backing from macOS.
xcrun actool "$PWD/Whisk.icon" --compile "$app/Contents/Resources" \
    --platform macosx --target-device mac --minimum-deployment-target 27.0 \
    --app-icon Whisk --output-partial-info-plist "$stage/icon.plist" >/dev/null
for key in CFBundleIconFile CFBundleIconName; do
    [[ "$(plutil -extract "$key" raw "$stage/icon.plist")" == "$(plutil -extract "$key" raw "$app/Contents/Info.plist")" ]]
done
[[ -s "$app/Contents/Resources/Whisk.icns" && -s "$app/Contents/Resources/Assets.car" ]]
# AppKit displays this resource below the version in the standard About panel.
# A source archive inside another checkout must not inherit its parent's ID.
if [[ -e "$whisk_src/.git" ]] && revision=$(git rev-parse --verify --short=7 HEAD 2>/dev/null); then
    changes=$(git status --porcelain)
    if [[ -n "$changes" ]]; then revision="$revision (modified)"; fi
    # Match the version label: 10-point system font and adaptive control text.
    cat > "$app/Contents/Resources/Credits.rtf" <<EOF
{\rtf1\ansi\cocoartf2908{\fonttbl{\f0\fnil .AppleSystemUIFont;}}
{\colortbl;\red0\green0\blue0;}
{\*\expandedcolortbl;\cssrgb\c0\c0\c0\c84706\cname controlTextColor;}
\qc\f0\fs20\cf1 Git commit $revision}
EOF
fi
# Embed only the Apple silicon runtime. Whisk runs outside the App Sandbox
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
        codesign --force --sign - "$@"
    else
        codesign --force --options runtime --timestamp --sign "$identity" "$@"
    fi
}
sign_code "$framework/Versions/Current/Autoupdate"
sign_code "$framework/Versions/Current/Updater.app"
sign_code "$framework"
sign_code --identifier com.github.shreeve.whisk.cli "$app/Contents/MacOS/whisk"
sign_code --identifier com.github.shreeve.whisk.engine "$app/Contents/MacOS/whisk-engine"
sign_code "$app"
codesign --verify --deep --strict --verbose "$app"
# macOS stops a program that runs inside an app before the app is signed.
verify_program "$app/Contents/MacOS/whisk"
verify_program "$app/Contents/MacOS/whisk-engine"

if $notarize; then
    # The installed copy must carry its own offline ticket.
    # Apple may already have a ticket for this exact signed executable.
    if xcrun stapler staple "$app" > "$stage/app-staple.log" 2>&1; then
        echo "Attached the existing app ticket"
    else
        archive="$stage/notarize.zip"
        ditto -c -k --keepParent "$app" "$archive"
        notarize_archive "$archive"
        xcrun stapler staple "$app"
    fi
    xcrun stapler validate "$app"
    codesign --verify --deep --strict "$app"
    syspolicy_check distribution "$app"
fi

if [[ -e "$dist/Whisk.app" ]]; then mv "$dist/Whisk.app" "$stage/previous.app"; fi
mv "$app" "$dist/"
published=true
echo "Verified $dist/Whisk.app ($version)"
