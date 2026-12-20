# Building and distributing PairSync

## Local build

Use an Apple silicon Mac with Swift 6, the macOS 27 SDK, stable Rust with Cargo, and CMake. Follow [the source setup](README.md#build-from-source) for Whisk 0.3.0 at `../whisk` or set `WHISK_SOURCE` to the absolute checkout path. Every packaged build compiles the CLI with its locked dependencies, signs it inside `Contents/MacOS`, and verifies the version and protocol. The DMG check compares the mounted helper to the signed original. When updating Whisk, update the source revision in the README and handoff, the version and protocol checks in `Scripts/build-app.sh`, and the protocol check in `Sources/WhiskTransfer.swift`. Test both directions. From the repository root, run the following commands.

```sh
./Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors
env -u CODESIGN_IDENTITY ./Scripts/build-app.sh --dmg
./Scripts/test-window.swift
```

The optional [window test](HANDOFF.md#test-the-packaged-window) requires a logged-in desktop and Accessibility access for your terminal. Run `open dist/PairSync.app` to try the app manually. Verify the packaged helper with `dist/PairSync.app/Contents/MacOS/whisk --version` and `dist/PairSync.app/Contents/MacOS/whisk --whisk-protocol`. Expect `whisk 0.3.0` and `WHISK-8`. Also check that `dist/PairSync.app/Contents/MacOS/whisk --whisk-stage-protocol` returns `pairsync/0.3.0/stage-v2`.

Omit `--dmg` for an app-only build. With no identity set, the script signs the complete app ad hoc for local use. It checks the arm64 executable, validates the property list and signature, and verifies the image checksum. It also mounts the DMG read-only, checks the enclosed app's signature, compares its executable with the built copy, and verifies the Applications link. It ejects the image before placing the outputs under `dist/` and writing the SHA-256 checksum to a companion `.dmg.sha256` file.

The DMG contains `PairSync.app` and a link to `/Applications`. Local rsync 3 must be installed separately. The app uses your existing SSH configuration.

SwiftPM resolves the pinned [Sparkle](https://sparkle-project.org/documentation/) framework. The packaging script embeds its arm64 runtime and license and signs each nested executable before the app. Local apps use the same signed feed and public key as releases. Their displayed version and disk image name end in `-dev`. The internal build number ends in `d1` so **Check for Updates…** offers the corresponding official release. Run the app from a writable folder after copying it out of the disk image.

## Prepare a release

Get explicit approval for external distribution, including submission to Apple. A push to `main` deploys Pages independently. Keep published setup instructions accurate until the release is live.

1. Check the planned `CFBundleShortVersionString` and ensure `CFBundleVersion` exceeds the last published build in [Resources/Info.plist](Resources/Info.plist). The bundle, Settings, and image name share this version. Keep the minimum system version in sync with [Package.swift](Package.swift).
2. Preserve the bundle identifier when upgrading existing users. Changing it requires a plan for migrating preferences.
3. Replace **Unreleased** in the [changelog](CHANGELOG.md) heading with the Mountain Time release date. Keep `## <version> · <date>` so `Scripts/make-appcast.sh` can extract the matching section. Verify the Whisk source revision with `git -C "${WHISK_SOURCE:-../whisk}" rev-parse HEAD`. Run the checks in [HANDOFF.md](HANDOFF.md), including the physical peer checks for transfer changes. When the artwork changes, regenerate the icon with `swift Scripts/create-icon.swift`. The normal build uses the checked-in icon.
4. For distribution outside the Mac App Store, use an available Developer ID Application identity and a configured Keychain profile for `notarytool`. Never put credentials in the repository.
5. Sparkle uses a separate Ed25519 key in the login Keychain under the account `pairsync`. On the feed-signing Mac, run `swift package resolve` and `.build/artifacts/sparkle/Sparkle/bin/generate_keys --account pairsync -p`. The public value must match `SUPublicEDKey` in the plist. Preserve the original key in an encrypted backup. When moving to a new Mac, transfer it securely using [Sparkle's key tools](https://sparkle-project.org/documentation/). Generating a replacement breaks trust with installed copies.

```sh
CODESIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" \
NOTARY_PROFILE="your-keychain-profile" \
./Scripts/build-app.sh --dmg --notarize
./Scripts/make-appcast.sh
```

Run the feed step only on the final stapled DMG. It embeds the matching changelog section, signs the feed and DMG with the PairSync key, and verifies both signatures and the version, bundle ID, URL, and byte count. Keep `CFBundleVersion` strictly increasing. If a release file changes, rebuild and verify the feed before uploading.

Setting a signing identity enables hardened runtime and a secure timestamp. **Only `--notarize` submits software to Apple.** PairSync verifies two distributable artifacts, the standalone app and the DMG. It attaches the app’s existing Apple ticket when available. Otherwise it submits a ZIP of the signed app, waits for acceptance and staples the app before creating the image. It then signs, submits, and staples the DMG. The script prints a submission ID and checks for `Accepted` for each upload.

The release check validates the ticket and runs `syspolicy_check distribution` on both the standalone bundle and the actual app on the read-only image. This catches a missing app ticket even if Gatekeeper accepts the DMG. The image is never rebuilt after submission. See [Apple’s packaging guide](https://developer.apple.com/documentation/xcode/packaging-mac-software-for-distribution).

## Set up another build Mac

The Developer ID Application identity signs the code. A Keychain profile for `notarytool` authenticates submissions to Apple. Check both from an interactive session on the build Mac.

1. Run `security find-identity -v -p codesigning`. If the identity is missing, use [Keychain Access on the original Mac](https://support.apple.com/guide/keychain-access/import-and-export-keychain-items-kyca35961/mac). Export the Developer ID Application identity with its private key as a password-protected `.p12`. Transfer it securely, import it into the new login Keychain, and verify the identity again.
2. Run `xcrun notarytool history --keychain-profile "your-keychain-profile"`. If needed, [create a separate app-specific password](https://support.apple.com/en-us/102654) and run `xcrun notarytool store-credentials "your-keychain-profile" --team-id TEAMID --apple-id "you@example.com"`. Enter the password only at the hidden prompt. The profile name is chosen locally. Test the history command again.
3. Keep encrypted identity backups in secure storage and remove temporary transfer copies after verification. A noninteractive SSH session can have different Keychain access from the logged-in desktop.

## Check the artifact

These commands use the final release filename. For a development image, append `-dev` to `version` before setting `dmg` and skip the notarization checks.

```sh
version=$(plutil -extract CFBundleShortVersionString raw Resources/Info.plist)
dmg="dist/PairSync-$version.dmg"
codesign --verify --deep --strict --verbose dist/PairSync.app
hdiutil verify "$dmg"
shasum -a 256 "$dmg"
(cd dist && shasum -a 256 -c "PairSync-$version.dmg.sha256")
```

For a notarized release, check [Apple’s notarization log](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow) for issues. Use the submission ID printed by the script.

```sh
xcrun notarytool log SUBMISSION_ID --keychain-profile "your-keychain-profile"
xcrun stapler validate "$dmg"
xcrun stapler validate dist/PairSync.app
spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
syspolicy_check distribution dist/PairSync.app
```

Transfer the final image to a Mac with no previous PairSync installation. Check its SHA-256 and ticket, open it with Gatekeeper enabled and copy the app to Applications. Eject the image and verify the installed signature, version, and executable. Launch the installed app and try a preview, a small transfer, and Undo Last Sync with disposable files. Distribute the verified image and its final checksum together. The build script does not publish releases or update the Homebrew cask.

## Publish to GitHub and Homebrew

1. Check that the release commit on `main` matches the tested build inputs. Tag that commit `v<version>` and push the tag.
2. Draft a [GitHub release](https://github.com/shreeve/pairsync/releases) for that tag. Attach `PairSync-<version>.dmg`, `PairSync-<version>.dmg.sha256`, and `appcast.xml` from `dist/`. Compare all three uploaded files with the originals before publishing. Make the release latest. Download the public assets again and verify that [the stable update URL](https://github.com/shreeve/pairsync/releases/latest/download/appcast.xml) serves the exact signed feed. Use **PairSync → Check for Updates…** on a disposable installation.
3. Update [the Homebrew cask](https://github.com/shreeve/homebrew-tap/blob/main/Casks/pairsync.rb) with the same version and final DMG hash. Keep `auto_updates true`, Sparkle livecheck by short version, and the macOS, architecture, and rsync requirements aligned with the app. Preserve Gatekeeper quarantine and leave recovery files out of `zap`.
4. After publishing the tap, refresh it and run `brew audit --cask --strict --online shreeve/tap/pairsync` and `brew fetch --cask shreeve/tap/pairsync`. Verify a fresh cask install, its signature, and the embedded CLI on a Mac without an existing PairSync installation. The cask uses the same DMG as Sparkle and GitHub.
5. Confirm that the [README](README.md), [handoff](HANDOFF.md), and [website FAQ](website/app/routes/index.rip) describe the published version and its Whisk requirements. [Rebuild the website](website/README.md) for any FAQ change. Verify Pages after the source push.
