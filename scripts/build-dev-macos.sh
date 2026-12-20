#!/bin/bash
# An isolated local app for testing the CLI and UI together. No release keys,
# update feed, installation, or changes to an existing application.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release --locked --bin whisk --target-dir target
swift build -c release --package-path macos --disable-automatic-resolution
bin=$(swift build -c release --package-path macos --show-bin-path)
out=$(mktemp -d "$PWD/target/dev.XXXXXXXX")
app="$out/Whisk Dev.app"
contents="$app/Contents"
mkdir -p "$contents"/{MacOS,Resources,Frameworks}
cp macos/Info.plist "$contents/"
plist="$contents/Info.plist"
plutil -replace CFBundleIdentifier -string com.github.shreeve.whisk.dev "$plist"
plutil -replace CFBundleDisplayName -string "Whisk Dev" "$plist"
for key in SUFeedURL SUEnableAutomaticChecks SUPublicEDKey; do
  plutil -remove "$key" "$plist"
done
cp "$bin/WhiskUpdater" target/release/whisk "$contents/MacOS/"
ditto "$bin/Sparkle.framework" "$contents/Frameworks/Sparkle.framework"
cp macos/.build/artifacts/sparkle/Sparkle/LICENSE "$contents/Resources/Sparkle-LICENSE.txt"
xcrun actool "$PWD/macos/Whisk.icon" --compile "$contents/Resources" \
  --platform macosx --target-device mac --minimum-deployment-target 13.0 \
  --app-icon Whisk --output-partial-info-plist "$out/icon.plist"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --deep --strict "$app"
help=$("$contents/MacOS/whisk" --help)
[[ "$help" == *"sync|mirror"* ]]
echo "$app"
