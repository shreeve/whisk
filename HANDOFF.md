# Whisk handoff

A snapshot from December 30, 2026. Read [AGENTS.md](AGENTS.md) first, then [how the engine works](docs/engine.md). The [changelog](CHANGELOG.md) and git history are the record after this date.

## Where things stand

- **0.5.0 is the current release**, published December 30, 2026. The app needs Apple silicon and macOS 27 or later. It installs from `Whisk.dmg`, the one-command installer, or Homebrew, and updates itself.
- Work happens on `main`. A push to `main` also deploys the [website](website/README.md).
- Releases use the script Whisk shares with the author’s other Mac apps. [How to release Whisk](docs/releasing.md) has the steps. Nothing is published without the owner’s word.

## Keep in mind

- **Keep the old update key while 0.4.3 copies are in use.** They trust the `ed25519` key, so the update feed is still signed with it. [The update keys](docs/releasing.md#the-update-keys) says exactly what must stay.
- **Install the same version on every computer.** The two ends check each other’s `PROTOCOL` number.
- Changes to comparing, copying, or the connection need a run of `scripts/bench.zsh`. The last results are in [the benchmarks](docs/benchmarks.md).
