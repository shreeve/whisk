#!/bin/bash
# Build the signed macOS cask archive and Sparkle feed. Publishing is separate.
set -euo pipefail
cd "$(dirname "$0")/.."
[[ "$(uname -m)" == arm64 ]] || { echo "Build on an Apple silicon Mac" >&2; exit 1; }
version=$(awk -F'"' '/^version = / {print $2;exit}' Cargo.toml)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
identity="$(security find-identity -v -p codesigning | awk '/"Developer ID Application:/ {print $2}')"
if [[ -n "${SIGN:-}" ]]; then identity="${SIGN:-}"; fi
[[ -n "$identity" && "$identity" != *$'\n'* ]] || { echo "Specify one Developer ID Application via SIGN" >&2; exit 1; }
profile="${NOTARY_PROFILE:-notary-tool}"
xcrun notarytool history --keychain-profile "$profile" >/dev/null
cargo build --locked --release --bin whisk --target-dir target
swift build -c release --package-path macos --disable-automatic-resolution
swift_bin="$(swift build -c release --package-path macos --show-bin-path)"
sparkle="$PWD/macos/.build/artifacts/sparkle/Sparkle"
[[ "$("$sparkle/bin/generate_keys" -p)" == "$(plutil -extract SUPublicEDKey raw macos/Info.plist)" ]]
out=$(mktemp -d "$PWD/target/whisk-$version.XXXXXXXX")
echo "Release directory: $out"
app="$out/Whisk.app"
contents="$app/Contents"
mkdir -p "$contents"/{MacOS,Frameworks,Resources} "$out/feed"
cp macos/Info.plist "$contents/"
for field in CFBundleVersion CFBundleShortVersionString; do
  plutil -replace "$field" -string "$version" "$contents/Info.plist"
done
cp "$swift_bin/WhiskUpdater" target/release/whisk "$contents/MacOS/"
[[ "$("$contents/MacOS/whisk" --version)" == "whisk $version" ]]
# Compile the white tile and transparent mark together. A bare mark gets
# an automatic gray backing from macOS.
xcrun actool "$PWD/macos/Whisk.icon" --compile "$contents/Resources" \
  --platform macosx --target-device mac --minimum-deployment-target 13.0 \
  --app-icon Whisk --output-partial-info-plist "$out/icon.plist"
for key in CFBundleIconFile CFBundleIconName; do
  [[ "$(plutil -extract "$key" raw "$out/icon.plist")" == "$(plutil -extract "$key" raw "$contents/Info.plist")" ]]
done
[[ -s "$contents/Resources/Whisk.icns" && -s "$contents/Resources/Assets.car" ]]
cp "$sparkle/LICENSE" "$contents/Resources/Sparkle-LICENSE.txt"
framework="$contents/Frameworks/Sparkle.framework"
ditto "$sparkle/Sparkle.xcframework/macos-arm64_x86_64/Sparkle.framework" "$framework"
sign() { codesign --force --options runtime --sign "$identity" --timestamp "$@"; }
sign "$framework/Versions/B/XPCServices/Installer.xpc"
sign --preserve-metadata=entitlements "$framework/Versions/B/XPCServices/Downloader.xpc"
sign "$framework/Versions/B/Autoupdate"
sign "$framework/Versions/B/Updater.app"
sign "$framework"
sign --identifier com.github.shreeve.whisk.cli "$contents/MacOS/whisk"
sign "$app"
codesign --verify --deep --strict "$app"
ditto -c -k --keepParent "$app" "$out/notarize.zip"
xcrun notarytool submit "$out/notarize.zip" --keychain-profile "$profile" --wait --output-format json >"$out/notary.json"
[[ "$(plutil -extract status raw "$out/notary.json")" == Accepted ]] || { echo "Check $out/notary.json" >&2; exit 1; }
xcrun stapler staple -q "$app"
xcrun stapler validate -q "$app"
spctl --assess -t execute -vv "$app"
archive="$out/feed/Whisk-$version.zip"
ditto -c -k --keepParent "$app" "$archive"
cp "$archive" "$out/Whisk.zip"
cp "macos/notes/$version.md" "$out/feed/Whisk-$version.md"
url="https://github.com/shreeve/whisk/releases/download/v$version/"
"$sparkle/bin/generate_appcast" --download-url-prefix "$url" --embed-release-notes --link https://github.com/shreeve/whisk "$out/feed"
feed="$out/feed/appcast.xml"
signature=$(xmllint --xpath 'string(//enclosure/@*[local-name()="edSignature"])' "$feed")
[[ -n "$signature" && "$(xmllint --xpath 'string(//enclosure/@url)' "$feed")" == "$url""Whisk-$version.zip" ]]
"$sparkle/bin/sign_update" --verify "$archive" "$signature"
shasum -a 256 "$archive"
