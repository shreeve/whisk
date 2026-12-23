# How to release Whisk

A release is one Mac app for Apple silicon with macOS 27 or later. Inside `Whisk.app/Contents/MacOS` are three programs: the app (`WhiskApp`), the `whisk` command, and the private helper for other Macs (`whisk-engine`).

The `whisk-app` Homebrew cask installs `Whisk.app` and links the command into Homebrew’s binary folder. The app updates itself with Sparkle. An update replaces the whole app, so all three programs change together and the link still works. A command or a helper that runs on its own does not update itself.

## What you need

- An Apple silicon Mac with Xcode, Rust, CMake, and the GitHub CLI.
- These in the login keychain. Keep all keys and passwords there.
  - A **Developer ID Application** signing identity. If there is more than one, name it in `SIGN`.
  - A `notarytool` profile named `notary-tool`. For another name, set `NOTARY_PROFILE`.
  - The Sparkle EdDSA signing key that matches the public key in `macos/Resources/Info.plist`.

## Try a preview

A preview is a signed build that is not notarized or published. It needs only the signing identity.

```sh
./scripts/release-macos.sh --preview 3   # makes dist/Whisk-preview.zip
```

Use a higher number for each preview. A preview has the same bundle identifier, settings, and update feed as a release. Its version ends in `-dev.3` and its build number in `d3`, which Sparkle counts as older than the release. So **Check for Updates…** can replace a preview with the release of the same version.

## Build the release

1. Choose a higher version number in `Cargo.toml`, and update `Cargo.lock`. The app takes both of its version numbers from there.
2. Give the version a dated section at the top of the [changelog](../CHANGELOG.md). It becomes the release notes. Check the README, the app guide, and the website against what you are releasing.
3. Run `scripts/check.sh OTHER-MAC`, with the SSH name of a second Mac, and `scripts/bench.zsh`.
4. Commit what you tested on `main`, and confirm that it is the commit you mean to release. The script refuses uncommitted changes.
5. Run `./scripts/release-macos.sh`. It builds the three programs, signs everything, sends the app to Apple, attaches Apple’s ticket, and checks that Gatekeeper accepts it. Then it makes the archive and the update feed, and checks their signatures.

The script prints a release directory. The next part uses it.

## Publish

**Get explicit approval before you publish.**

A push to `main` changes nothing for Homebrew or Sparkle, but it [deploys the website](../website/README.md). So push the release commit only when the release is ready.

First make sure that the version number has never been used, and that your checkout is at the commit you built. Never replace the versioned archive of a published release. Then set `out` to the release directory and run:

```sh
version=$(plutil -extract CFBundleVersion raw "$out/Whisk.app/Contents/Info.plist")
git tag "v$version"
git push origin "v$version"
gh release create "v$version" --verify-tag --latest --title "Whisk $version" \
  --notes-file "$out/feed/Whisk-$version.md" "$out/Whisk.zip" \
  "$out/feed/Whisk-$version.zip" "$out/feed/appcast.xml"
shasum -a 256 "$out/feed/Whisk-$version.zip"
```

After that:

1. In `shreeve/homebrew-tap`, set the version and the SHA-256 in `Casks/whisk-app.rb`. Test the cask, then push the tap.
2. Check that the public [update feed](https://github.com/shreeve/whisk/releases/latest/download/appcast.xml) points to the versioned archive.
3. In Whisk, choose **Check for Updates…** to check that the app can read the feed.
4. To test a whole upgrade, install the previous release, update it, and run `whisk --version` through the Homebrew link.
