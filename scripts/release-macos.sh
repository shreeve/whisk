#!/bin/bash
# Build the signed macOS cask archive and Sparkle feed. Publishing is separate.
set -euo pipefail
cd "$(dirname "$0")/.."
[[ "$(uname -m)" == arm64 ]] || { echo "Build on an Apple silicon Mac" >&2; exit 1; }
preview=false
if (( $# )); then
  if [[ $# != 2 || "$1" != --preview || ! "${2:-}" =~ ^[1-9][0-9]*$ ]]; then
    echo "Usage: $0 [--preview NUMBER]" >&2
    exit 2
  fi
  preview=true
fi
version=$(awk -F'"' '/^version = / {print $2;exit}' Cargo.toml)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
identity="${SIGN:-$(security find-identity -v -p codesigning | awk '/"Developer ID Application:/ {print $2}')}"
[[ -n "$identity" && "$identity" != *$'\n'* ]] || { echo "Specify one Developer ID Application via SIGN" >&2; exit 1; }
export CODESIGN_IDENTITY="$identity"
if $preview; then
  macos/Scripts/build-app.sh --preview "$2"
  ditto -c -k --keepParent dist/Whisk.app dist/Whisk-preview.zip
  exit 0
fi
# The version's section of the changelog, without its heading.
notes=$(awk -v heading="## $version · " 'index($0, "## ") == 1 {found = index($0, heading) == 1; next} found' CHANGELOG.md)
[[ "$notes" == *[![:space:]]* ]] && ! grep -q "^## $version · Unreleased" CHANGELOG.md ||
  { echo "Give $version a dated section in CHANGELOG.md" >&2; exit 1; }
[[ -z "$(git status --porcelain)" ]] || { echo "Commit the release before building it" >&2; exit 1; }
export NOTARY_PROFILE="${NOTARY_PROFILE:-notary-tool}"
xcrun notarytool history --keychain-profile "$NOTARY_PROFILE" >/dev/null
swift package --package-path macos resolve
sparkle="$PWD/macos/.build/artifacts/sparkle/Sparkle"
plist=macos/Resources/Info.plist
[[ "$("$sparkle/bin/generate_keys" -p)" == "$(plutil -extract SUPublicEDKey raw "$plist")" ]] ||
  { echo "The Sparkle key does not match $plist" >&2; exit 1; }
macos/Scripts/build-app.sh --notarize
app=dist/Whisk.app
xcrun stapler validate -q "$app"
spctl --assess -t execute -vv "$app"
# An isolated directory prevents older archives and unrelated files entering the feed.
mkdir -p target
out=$(mktemp -d "$PWD/target/whisk-$version.XXXXXXXX")
echo "Release directory: $out"
mkdir "$out/feed"
ditto "$app" "$out/Whisk.app"
archive="$out/feed/Whisk-$version.zip"
ditto -c -k --keepParent "$out/Whisk.app" "$archive"
cp "$archive" "$out/Whisk.zip"
printf '## Whisk %s\n%s\n' "$version" "$notes" > "$out/feed/Whisk-$version.md"
url="https://github.com/shreeve/whisk/releases/download/v$version/"
"$sparkle/bin/generate_appcast" --download-url-prefix "$url" --embed-release-notes --link https://github.com/shreeve/whisk "$out/feed"
feed="$out/feed/appcast.xml"
read_feed() { xmllint --nonet --xpath "string(/rss/channel/$1)" "$feed"; }
[[ "$(read_feed "*[local-name()='bundleIdentifier']")" == "$(plutil -extract CFBundleIdentifier raw "$plist")" &&
   "$(read_feed "item/*[local-name()='version']")" == "$version" &&
   "$(read_feed "item/*[local-name()='minimumSystemVersion']")" == "$(plutil -extract LSMinimumSystemVersion raw "$plist")"* &&
   "$(read_feed "item/enclosure/@url")" == "${url}Whisk-$version.zip" &&
   "$(read_feed "item/enclosure/@length")" == "$(stat -f %z "$archive")" &&
   -n "$(read_feed "item/description")" ]] || { echo "The feed does not match this release" >&2; exit 1; }
signature=$(read_feed "item/enclosure/@*[local-name()='edSignature']")
[[ -n "$signature" ]] || { echo "The archive has no Sparkle signature" >&2; exit 1; }
"$sparkle/bin/sign_update" --verify "$archive" "$signature"
"$sparkle/bin/sign_update" "$feed"
"$sparkle/bin/sign_update" --verify "$feed"
shasum -a 256 "$archive"
