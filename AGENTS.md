# Working on Whisk

Whisk is one Rust engine with two thin front ends: the `whisk` command and the Mac app. Read [how the engine works](docs/engine.md) first. It has the source map and the rules that every change must keep.

Check `git status -sb` before editing, and keep work already in progress. Ask the owner before you push, tag, release, or replace an installed app. A push to `main` also deploys the website.

## Where code goes

- **Transfer rules belong in `src/sync/`,** once. The front ends build a request, show the review, and apply it. If the command and the app need the same thing, it goes into `src/transfer.rs`.
- **The app has no engine of its own.** [`include/whisk.h`](include/whisk.h) is its whole contract. Change the header, `src/ffi.rs`, and `macos/Sources/WhiskJob.swift` together.
- **Whatever the app can do, the command can do** with an option of the same name. `SyncPlan.command` turns one into the other, and a test runs the result.
- **Change the number in `PROTOCOL`** in `src/ssh/connection.rs` whenever the two ends would no longer understand each other.
- Prefer removing code to adding a mode. Speed is a feature: run `scripts/bench.zsh` after changing a comparison, a copy, or the connection.

## Checks

```sh
scripts/check.sh              # Format, lints, engine, command, app, a second disk
scripts/check.sh studio.local # The same, and a real copy to another Mac
```

Use disposable folders only, never a real backup. The app’s SSH tests start their own server on this Mac. On a shared build Mac, run heavy work through Ripsaw, such as `~/.local/bin/ripsaw run -j whisk:check --max-job 1 -t 20m -- <command>`.

Engine rules are tested in Rust, in `tests/engine` and next to the code. Swift tests cover the app, the bridge, and connections. Look at rendered screens before calling a change to the app done: `website/capture.py` draws the real views without opening a window.

Keep host names, private paths, and credentials out of commits.

## Words

Write for someone who has never seen the code. Say copy, sync, skip, and delete, not stage, publish, or receipt. Show sizes in MB and GB. Update the [README](README.md), the [app guide](docs/app.md), the [changelog](CHANGELOG.md), and `whisk --help` with the behavior.

## Keyboard focus in the app

Focus rings stay off until the person turns on **Settings → General → Show keyboard focus**. Then show them for keyboard use and hide them after a click. Keep the tab order, shortcuts, focus after closing a sheet, and VoiceOver working with either setting.
