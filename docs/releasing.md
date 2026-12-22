# Releasing Whisk for macOS

Whisk ships as an Apple silicon app bundle for macOS 27 and later. The `whisk-app` cask installs `Whisk.app` and links `Whisk.app/Contents/MacOS/whisk` into Homebrew’s binary directory. The bundle also holds the app (`WhiskApp`) and the private helper (`whisk-engine`). The Swift app handles Sparkle updates. A bundle replacement keeps the link valid and replaces all three programs. A standalone CLI or remote helper does not run Sparkle.

## Local previews

Run `./scripts/release-macos.sh --preview 3` with a Developer ID Application identity, increasing the number for each preview. The signed preview shares the release bundle identifier, preferences, and Sparkle feed. Its display version ends in `-dev.3` and its build number ends in `d3`, so **Check for Updates…** can install the corresponding official release. The script creates a ZIP and skips notarization and publishing.

## Build and sign

Use an Apple silicon Mac with Xcode, Rust, CMake and GitHub CLI. The login keychain must contain a Developer ID Application signing identity, a notarytool profile and the Sparkle EdDSA signing key matching the public key in `macos/Resources/Info.plist`. Set `SIGN` if multiple Developer ID identities are available. The profile defaults to `notary-tool` and can be selected with `NOTARY_PROFILE`. Keep private keys and credentials in the keychain.

1. Choose a higher semantic version in `Cargo.toml`, update the lockfile, and add `macos/notes/<version>.md`. Check the changelog, README, handoff, and site against the release. The packaging script derives both bundle versions from Cargo.
2. Run the [full verification sequence](../HANDOFF.md#run-the-checks), including the [app tests](../macos/HANDOFF.md). Confirm the version and protocol probes. Commit the tested release on main and confirm the target commit.
3. Run `./scripts/release-macos.sh`. It builds the app, command, and helper, signs nested components, submits the bundle to Apple, staples the ticket, checks Gatekeeper and verifies the Sparkle signature on the versioned archive. Use the printed release directory for the next step.

## Publish

Publishing requires explicit release approval. A push to main leaves Homebrew and Sparkle unchanged but [deploys the website](../website/README.md), so push the release commit when the release is ready. For the following commands, set `out` to the printed release directory. Confirm the version is unused and the release commit matches the built source. Keep the versioned archive immutable.

```sh
version=$(plutil -extract CFBundleVersion raw "$out/Whisk.app/Contents/Info.plist")
git tag "v$version"
git push origin "v$version"
gh release create "v$version" --verify-tag --latest --title "Whisk $version" \
  --notes-file "macos/notes/$version.md" "$out/Whisk.zip" \
  "$out/feed/Whisk-$version.zip" "$out/feed/appcast.xml"
shasum -a 256 "$out/feed/Whisk-$version.zip"
```

Set the matching version and SHA-256 in `Casks/whisk-app.rb` in `shreeve/homebrew-tap`. Test the cask and push the tap update. Verify the public [appcast](https://github.com/shreeve/whisk/releases/latest/download/appcast.xml) points to the immutable versioned archive. In Whisk, choose **Check for Updates…** to check the feed. For an end-to-end upgrade, start from the previous installed release, complete the update, and check `whisk --version` through the Homebrew link.
