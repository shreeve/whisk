#!/bin/bash
# Sign the final, stapled DMG and its Sparkle feed. Never modify the DMG.
set -euo pipefail
cd "$(dirname "$0")/.."

fail() { echo "error: $*" >&2; exit 1; }
plist=Resources/Info.plist
version=$(plutil -extract CFBundleShortVersionString raw "$plist")
build=$(plutil -extract CFBundleVersion raw "$plist")
identifier=$(plutil -extract CFBundleIdentifier raw "$plist")
url=https://github.com/shreeve/pairsync
file="PairSync-$version.dmg"
bin=.build/artifacts/sparkle/Sparkle/bin
account=pairsync

[[ -x "$bin/generate_appcast" ]] || fail "Resolve the pinned Sparkle package first."
[[ $(plutil -extract SUFeedURL raw "$plist") == "$url/releases/latest/download/appcast.xml" ]] ||
    fail "Unexpected update feed URL."
key=$("$bin/generate_keys" --account "$account" -p) || fail "Missing PairSync update key in Keychain."
[[ "$key" == "$(plutil -extract SUPublicEDKey raw "$plist")" ]] || fail "Wrong PairSync update key."
(cd dist && shasum -a 256 -c "$file.sha256")
codesign --verify --strict "dist/$file"
xcrun stapler validate "dist/$file"

# An isolated directory prevents older DMGs and unrelated files entering the feed.
stage=$(mktemp -d "$PWD/dist/.appcast.XXXXXXXX")
trap 'rm -r "$stage"' EXIT
cp "dist/$file" "$stage/"
awk -v version="$version" '/^## / { if (found) exit; found = ($2 == version); next }
    found && NF { print }' CHANGELOG.md > "$stage/PairSync-$version.md"
[[ -s "$stage/PairSync-$version.md" ]] || fail "No release notes for $version."
prefix="$url/releases/download/v$version/"
"$bin/generate_appcast" --account "$account" --download-url-prefix "$prefix" \
    --embed-release-notes --link "$url" "$stage"

feed="$stage/appcast.xml"
read_feed() { xmllint --nonet --xpath "string(/rss/channel/$1)" "$feed"; }
[[ $(read_feed "*[local-name()='bundleIdentifier']") == "$identifier" &&
   $(read_feed "item/*[local-name()='version']") == "$build" &&
   $(read_feed "item/*[local-name()='shortVersionString']") == "$version" &&
   $(read_feed "item/enclosure/@url") == "$prefix$file" &&
   $(read_feed "item/enclosure/@length") == "$(stat -f %z "dist/$file")" &&
   -n $(read_feed "item/description") ]] || fail "Feed does not match this release."
signature=$(read_feed "item/enclosure/@*[local-name()='edSignature']")
[[ -n "$signature" ]] || fail "Missing DMG signature."
"$bin/sign_update" --account "$account" --verify "$feed"
"$bin/sign_update" --account "$account" --verify "dist/$file" "$signature"
mv "$feed" dist/appcast.xml
echo "Verified dist/appcast.xml for $version ($build)"
