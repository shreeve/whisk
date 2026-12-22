# Whisk handoff

Read [AGENTS.md](AGENTS.md) for working rules and [README.md](README.md) for command examples. Start in the repository root. Run `git status -sb` before editing. A clean clone needs no files from another agent’s workspace.

## Release and source

| Scope | Version | Helper | Behavior |
| --- | --- | --- | --- |
| [Published release](https://github.com/shreeve/whisk/releases/tag/v0.3.0) | 0.3.0 | WHISK-8 | Preserves link text, including dangling and absolute links. Reports skipped pipes, sockets, and devices. |
| [Development source](docs/engine.md) | 0.4.0 | WHISK-8, private engine-13 | One Mac app and an addition-only command. Streaming folder Copy, reviewed Copy, Update, and Mirror with optional verification on local storage, SSH, and Thunderbolt. |

**Mac app:** `macos/Scripts/build-app.sh` builds the static library, app, command, and private `whisk-engine` helper from this source into `dist/Whisk.app`. Check `pairsync/0.4.0/engine-13` via `--whisk-engine-protocol`. See the [packaging contract](docs/engine.md#peer-and-packaging-boundary) and [action plan](ACTION-PLAN.md).

Use `./target/release/whisk` after building. A bare `whisk` may run an installed release. Verify the build with `--version` and `--whisk-protocol`. The CLI version comes from Cargo. Sparkle and Homebrew follow published release assets. A source push does not update either distribution.

## Run the checks

Use current stable Rust, Cargo, a C toolchain, CMake, zsh, zstd, system tar, Python 3, and the OpenSSH client and server tools. The Rust CLI supports macOS and Linux. Run these from the root as an ordinary user.

```sh
cargo fmt --check
cargo test --locked
./scripts/check.zsh
./target/release/whisk --version
./target/release/whisk --whisk-protocol
./target/release/whisk --whisk-engine-protocol
python3 -B scripts/check-remote-sync.py
python3 -B scripts/check-json.py
python3 -B scripts/check-ssh.py
```

The zsh check builds the release CLI and both Cargo examples in `target/release/`. It checks ordered tar output, a zstd round trip, and a native local copy. Both Python suites use disposable loopback SSH servers. They cover JSON, cancellation, staged publication, SSH channels, direct TLS, and helper isolation. The ignored Rust receiver benchmark is an [optional measurement](docs/benchmarks.md#isolating-the-receiver).

For the Mac app, run `macos/Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors` and `macos/Scripts/test-volume.sh`. The [app maintainer guide](macos/HANDOFF.md) covers the source map, physical tests, and window tests. Signing credentials are needed for distribution, not the normal test suite.

For a hardware check of the command, use a trusted second Mac with a verified, noninteractive SSH login and an active Thunderbolt Bridge. Set `peer` to its SSH name. These tests can install or replace a standalone helper on the peer. Use a disposable test account or an explicitly approved host.

```sh
python3 -B scripts/check-bridge.py "$peer"
```

See the [two-Mac app check](macos/HANDOFF.md#two-mac-whisk-check) for the app. See [verification](docs/verification.md) for independent content checks, metadata limits, and recovery after interruption.

## Where to change things

| Concern | Start here |
| --- | --- |
| Arguments, JSON events, cancellation | [CLI](src/main.rs), [planner](src/plan.rs) |
| Read-only comparison, scope, per-job cancellation | [Library API](src/sync/mod.rs), [job token](src/job.rs), [fixtures](tests/compare.rs) |
| Fast local comparison: read ahead with every core | [Folder pairs](src/sync/ahead.rs), [planner](src/sync/plan.rs) |
| One-pass local Sync and Copy, folder clones | [Sync](src/sync/direct.rs), [Copy](src/sync/copy.rs), [fixtures](tests/direct_sync.rs) |
| Approved file additions and interruption checks | [Writer](src/sync/apply.rs), [journal](src/sync/journal.rs), [fixtures](tests/approved_copy.rs) |
| Single selected folder Copy | [Source walk](src/sync/walk.rs), [private staging](src/sync/apply/stream.rs), [remote authorization](src/sync/remote/source.rs) |
| Conflicts, staging, no-replace publication | [Controller](src/lib.rs) |
| Ordered tar/PAX, buffering, extraction | [Sender](src/sender.rs), [ring](src/ring.rs), [receiver](src/receiver.rs) |
| Remote helper and SSH channels | [SSH controller](src/ssh/mod.rs), [bootstrap](src/ssh/bootstrap.sh), [sessions](src/ssh/channels.rs), [framing](src/ssh/wire.rs) |
| Cable discovery and TLS | [Bridge](src/ssh/bridge.rs), [direct path](src/ssh/direct.rs) |
| Mac app, tests, updates | [Maintainer guide](macos/HANDOFF.md), [sources](macos/Sources/), [tests](macos/Tests/), [release guide](docs/releasing.md) |
| Public site and artwork | [Site build](website/README.md), [brand assets](docs/assets/README.md) |

## Contracts worth checking first

- One source without a destination slash names a new target. A destination slash requires an existing directory. Multiple sources keep their names. Publication into an existing directory is atomic per item. A failure during publication may leave a subset visible.
- The command copies. The app calls the [Rust binding](src/ffi.rs) for review, approval, execution, and recovery. Rebuild the app after changing the binding.
- Check both [source request tests](docs/verification.md) with `cargo test --locked --lib sync::remote::source::tests::copy_`. Copy reviews are inventory only. The approved data reply carries metadata and any verification digest. Keep separate metadata updates and their optional rereads confined to Update and Mirror.
- Run `cargo test --locked --lib sync::compare` and `cargo test --locked --test compare` for local scheduling changes. Check the lock boundary, poisoned locks, exact read counts, and ordered metadata decisions. The `mixed_probe_rounds` fixture in `remote_sync` checks the same rows locally and in both SSH directions.
- Check the [remote engine](src/sync/remote.rs) through `scripts/check-remote-sync.py`. Use `scripts/measure-bridge.py "$peer" --engine` for approved two-Mac tests. The standalone helper lives at `~/.local/bin/whisk`. Private engine transfers use `~/.local/lib/<engine protocol>/whisk`. A managed symlink must survive incompatible helper negotiation.
- For [JSON consumers](docs/design.md#transfer-events), drain stderr alongside stdout. Require a final `complete` event and a zero exit status. Inspect `skipped` events. Zero copied entries can be a success without a new target.
- SSH controls setup. The verified Thunderbolt route carries a separate TLS stream. Route selection happens before the payload. Inspect `-v` or the JSON route event. Transfer completion does not prove an independent SHA-256 comparison or a durable disk flush.
- Test each Mac as controller. An authenticated SSH session over the bridge can work even if the controller cannot open the separate data socket. Check the launch environment and Local Network access. The app reports unreachable routes and offers instructions for a manual SSH retry.
- Budget fixtures by logical length unless allocation is measured throughout creation. On APFS, writing markers at opposite ends of a file can allocate the entire gap. Check free space on both hosts during generation and retain a reserve for other users.

## Work remaining

Read [reviewed local file additions](docs/engine.md#reviewed-local-file-additions) for storage requirements and [Update and Mirror](docs/engine.md#update-mirror-and-remote-jobs) for occupied-name safeguards. Exercise very wide directories, interrupted stages, incomplete link groups, and mixed workloads before release. The [physical benchmark](docs/benchmarks.md#whisk-04-reviewed-engine-physical-thunderbolt) uses clone-backed sources.

1. For each release, repeat hardware checks with matching helpers, and follow the [release guide](docs/releasing.md). Keep the README, handoff, changelog, and site in sync.
2. The [compression experiment](docs/benchmarks.md#experimental-compression-and-sparse-writes) is measurement history. The CLI has no built-in payload compression or sparse-file optimization. The reviewed Rust writer preserves supported sparse extents. Retest representative files on idle machines with ample free space before choosing a codec.
3. Remote-to-remote transfers and ignore files are planned. The [design](docs/design.md) separates the controller from the data endpoints. The CLI rejects two remote endpoints today.
