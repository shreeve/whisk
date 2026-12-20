# Whisk handoff

Read [AGENTS.md](AGENTS.md) for working rules and [README.md](README.md) for command examples. Start in the repository root. Run `git status -sb` before editing. A clean clone needs no files from another agent’s workspace.

## Release and source

| Scope | Version | Helper | Behavior |
| --- | --- | --- | --- |
| [Published Mac release](https://github.com/shreeve/whisk/releases/tag/v0.3.0) | 0.3.0 | WHISK-8 | Preserves link text, including dangling and absolute links. Reports skipped pipes, sockets, and devices. |

Use `./target/release/whisk` after building. A bare `whisk` may run an installed release. Verify the build with `--version` and `--whisk-protocol`. The CLI version comes from Cargo. Sparkle and Homebrew follow published release assets. A source push does not update either distribution.

The development checkout adds reviewed **local** folder jobs. Check `--help` for `sync|mirror`; the package version alone does not identify this feature. `./scripts/build-dev-macos.sh` builds a separate local app with the matching CLI and updates disabled. Keep public distribution and the deployed PairSync helper separate.

## Run the checks

Use current stable Rust, Cargo, a C toolchain, CMake, zsh, zstd, system tar, Python 3, and the OpenSSH client and server tools. The Rust CLI supports macOS and Linux. Run these from the root as an ordinary user.

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
./scripts/check.zsh
./target/release/whisk --version
./target/release/whisk --whisk-protocol
python3 -B scripts/check-json.py
python3 -B scripts/check-ssh.py
```

The zsh check builds the release CLI and both Cargo examples in `target/release/`. It checks ordered tar output, a zstd round trip, and a native local copy. Both Python suites use disposable loopback SSH servers. They cover JSON, cancellation, staged publication, SSH channels, direct TLS, and helper isolation. The ignored Rust receiver benchmark is an [optional measurement](docs/benchmarks.md#isolating-the-receiver).

On macOS, use Xcode with Swift 5.9 or later. After building the release CLI, run `swift test --package-path macos -c release`. SwiftPM resolves Sparkle. The app model tests use the CLI at the path above. Signing credentials are needed for distribution, not the normal test suite.

For a hardware check, use a trusted second Mac with a verified, noninteractive SSH login and an active Thunderbolt Bridge. Set `peer` to its SSH name. These tests can install or replace a standalone helper on the peer. Use a disposable test account or an explicitly approved host.

```sh
python3 -B scripts/check-bridge.py "$peer"
WHISK_TEST_PEER="$peer" swift test --package-path macos -c release
```

The two-Mac Swift test skips when `WHISK_TEST_PEER` is unset. See [verification](docs/verification.md) for independent content checks, metadata limits, and recovery after interruption.

## Where to change things

| Concern | Start here |
| --- | --- |
| Arguments, JSON events, cancellation | [CLI](src/main.rs), [planner](src/plan.rs) |
| Folder commands, inventories, approval, and publication | [Commands](src/review.rs), [review](src/sync/mod.rs), [scan](src/sync/scan.rs), [apply](src/sync/apply.rs), [tests](tests/sync.rs) |
| Conflicts, staging, no-replace publication | [Controller](src/lib.rs) |
| Ordered tar/PAX, buffering, extraction | [Sender](src/sender.rs), [ring](src/ring.rs), [receiver](src/receiver.rs) |
| Remote helper and SSH channels | [SSH controller](src/ssh/mod.rs), [bootstrap](src/ssh/bootstrap.sh), [sessions](src/ssh/channels.rs), [framing](src/ssh/wire.rs) |
| Cable discovery and TLS | [Bridge](src/ssh/bridge.rs), [direct path](src/ssh/direct.rs) |
| Mac app, tests, updates | [SwiftUI sources](macos/Sources/WhiskUpdater/), [tests](macos/Tests/WhiskTests/), [release guide](docs/releasing.md) |
| Public site and artwork | [Site build](website/README.md), [brand assets](docs/assets/README.md) |

## Contracts worth checking first

- One source without a destination slash names a new target. A destination slash requires an existing directory. Multiple sources keep their names. Publication into an existing directory is atomic per item. A failure during publication may leave a subset visible.
- Whisk's folder workspace and CLI use the same reviewed Rust engine. Fast comparison uses size and mtime; `--checksum` and Verify use XXH3-128. Keep type, mode, scope, and identity guards intact. Require an exact plan ID for updates and a separate Mirror review for deletion. [Preserve interrupted transactions](docs/verification.md#interrupted-publication). No Undo or splicing.
- PairSync's protocol 8 integration launches its own bundled CLI, checks its protocol, and supplies a verified SSH control socket. A selection can travel in one `--files-from0` stream. An end-to-end PairSync change also needs the matching PairSync checkout and a rebuilt app.
- PairSync live selections use the [private staging receipt](docs/design.md#pairsync-staging-receipts) and an isolated `stage-v4` helper. Run `scripts/check-ssh.py` for both directions, including hard links. Keep the Undo record encoding in `src/stage.rs` synchronized with PairSync’s `WhiskTree.swift`.
- The standalone helper lives at `~/.local/bin/whisk`. Pinned PairSync transfers use `~/.local/lib/pairsync/<Whisk version>/whisk`. Keep the protocol probe, bootstrap, and both sides of the wire in sync. A managed symlink must survive incompatible helper negotiation.
- For [Copy JSON consumers](docs/design.md#transfer-events), drain stderr alongside stdout. Require a final `complete` event and a zero exit status. Inspect `skipped` events. Zero copied entries can be a success without a new target. [Folder previews](docs/design.md#reviewed-folder-jobs) end with `plan`. Folder applies end with `complete`.
- SSH controls setup. The verified Thunderbolt route carries a separate TLS stream. Route selection happens before the payload. Inspect `-v` or the JSON route event. Transfer completion does not prove an independent SHA-256 comparison or a durable disk flush.

## Work remaining

Validate on physical Thunderbolt and external drives and run the Linux suite natively. Larger milestones include bounded plan storage and paging, reviewed SSH folder jobs with equivalent authorization and recovery, and wider metadata and hard-link support. Preserve external PairSync installations and archives. Validate keyboard focus and VoiceOver interactively before release.

1. For each release, confirm the paired app build, repeat hardware checks with matching helpers, and follow the [release guide](docs/releasing.md). Keep the README, handoff, changelog, and site in sync.
2. The [compression experiment](docs/benchmarks.md#experimental-compression-and-sparse-writes) is measurement history. Production Whisk has no built-in payload compression or sparse-file optimization. Retest representative files on idle machines with ample free space before choosing a codec.
3. Remote-to-remote transfers and ignore files are planned. The [design](docs/design.md) separates the controller from the data endpoints. The CLI rejects two remote endpoints today.
