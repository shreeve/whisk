# How to release Whisk

A release is one Mac app for Apple silicon with macOS 27 or later. Inside `Whisk.app/Contents/MacOS` are three programs: the app (`WhiskApp`), the `whisk` command, and the private helper for other Macs (`whisk-engine`).

The `whisk-app` Homebrew cask installs `Whisk.app` and links the command into Homebrew’s binary folder. `install.sh` installs it too, and links the command into `~/.local/bin`. The app updates itself with Sparkle. An update replaces the whole app, so all three programs change together and the link still works. A command or a helper that runs on its own does not update itself.

Whisk is released by the script it shares with the author’s other Mac apps, in [shreeve/homebrew-tap](https://github.com/shreeve/homebrew-tap/tree/main/release). That page has the one-time setup: the Developer ID, the `notary-tool` profile, and the update keys. Whisk’s own settings are in `release/apps/whisk.sh` there. A build also needs Xcode, Rust, and CMake.

## Try a preview

A preview is a signed build that is not notarized or published.

```sh
CODESIGN_IDENTITY="Developer ID Application: …" macos/Scripts/build-app.sh --preview 3   # makes dist/Whisk.app
```

Use a higher number for each preview. A preview has the same bundle identifier, settings, and update feed as a release. Its version ends in `-dev.3` and its build number in `d3`, which Sparkle counts as older than the release. So **Check for Updates…** can replace a preview with the release of the same version.

## Release

1. Give the version a dated section at the top of the [changelog](../CHANGELOG.md). It becomes the release notes. Check the README, the app guide, and the website against what you are releasing.
2. Run `scripts/check.sh OTHER-MAC`, with the SSH name of a second Mac, and `scripts/bench.zsh`.
3. Commit what you tested on `main`. Don’t push it: the release does, and a push [deploys the website](../website/README.md).
4. **Get explicit approval before you publish.** Then, in the tap:

```sh
release/release whisk X.Y.Z --dry-run   # build and notarize; publish nothing
release/release whisk X.Y.Z             # publish, and update the Homebrew cask
```

The script sets the version in `Cargo.toml` and `Cargo.lock` and commits it. It then builds, signs, and notarizes the app and `Whisk.dmg`, checks the update feed, and pushes and publishes everything at once.

`install.sh` is a rendered copy of the shared installer. Change the shared one.

## The update keys

Up to 0.4.3, Whisk shared an update key with Transfer, named `ed25519` in the login keychain. 0.5.0 moved to its own, named `whisk`. Older copies accept later versions only because of these four things, so keep them while such copies are in use:

- The feed itself is still signed with `ed25519` (`feed_key` in the settings).
- The feed names Whisk’s bundle identifier. The script adds it when `feed_key` is set.
- The disk image is signed with the same Developer ID as before, and notarized.
- The feed gives the disk image’s signature by the `whisk` key, which the new version trusts.

Whisk no longer sets `SURequireSignedFeed`, `SURequireFeedBundleIdentifier`, or `SUVerifyUpdateBeforeExtraction`. With the first, 0.5.0 would refuse the feed that older copies need, and with only the second, Sparkle does not start. Sparkle still checks each update’s signature before it installs it.

To test an update before shipping it, dry-run the new version and serve its folder with a feed that names a local address. Then set `SUFeedURL` with `defaults write com.github.shreeve.whisk`, open a copy of the current release, and choose **Check for Updates…**. Delete the setting afterwards.
