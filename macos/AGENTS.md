# PairSync

## Start here

- Read [HANDOFF.md](HANDOFF.md) for the transfer paths, tests, and current release boundary. [README.md](README.md) covers the user experience. [LAUNCH.md](LAUNCH.md) covers packaging and distribution.
- Run `git status -sb`, `git branch -avv`, and `git worktree list` first. Keep the main checkout on `main`. Preserve other work. Use a separate worktree for a requested branch and remove it after merge. Never discard unmerged work.
- A source push to `main` deploys the [website](website/README.md) from `docs/`. Publish binaries, tags, the Sparkle feed, or the Homebrew cask only with explicit owner approval. Keep signing material out of Git.
- Make focused changes. Reproduce bugs before fixing them, add regression coverage, and read test results before landing. Preserve benchmark data. Use brief imperative commit messages without attribution trailers.

## Development checks

Use a logged-in Apple silicon Mac with the macOS 27 SDK, Swift 6, Rust, Cargo, CMake, and the [matching Whisk source](README.md#build-from-source). Run `bash Scripts/build-whisk.sh` before direct SwiftPM checks. The loopback and packaging scripts build the library and helper together. Derive the expected private protocol from the linked library.

Run `./Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors` for transfer changes. On shared build Macs, serialize heavy work through Ripsaw, e.g. `~/.local/bin/ripsaw run -j pairsync:check --max-job 1 -t 20m -- ./Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors`. Use only disposable fixtures and isolated recovery stores. Physical peer and foreground checks need a trusted test Mac or a quiet desktop respectively. See [test instructions](HANDOFF.md#run-the-checks).

## Transfer rules

- Keep direction separate from the action. An empty selection always requires whole-folder confirmation. Copy authorizes additions only. Keep extras by default and require review for deletions and type replacements.
- Preserve symlink text, including dangling links. Skip and report source FIFOs, Unix sockets, character devices, and block devices. Protect the corresponding destination paths and their children.
- Keep the approved scope, identity checks, private staging, recovery lock, staging and metadata checks, and receiver receipt intact. Preserve existing recovery archives and private slots. Require fresh inspection and explicit confirmation to acknowledge an interruption. Keep the optional post-transfer reread independent of checksum comparison during planning. Never authorize a deletion from a cached comparison. Stop on ambiguity. Never retry a write on another route after publication starts.

## Keyboard focus

Use `:focus-visible` behavior throughout the app. Hide focus rings after mouse clicks, show a subtle outline for keyboard navigation, and preserve keyboard focus and accessibility.

- Leave focus indicators off until the user enables **Settings → General → Show keyboard focus**. Remember the choice across launches.
- Use the same rule in windows, sheets, dialogs, and file lists. When enabled, show a thin outline that follows the control’s shape. Hide it on pointer input, including when a sheet closes and focus returns to its opener.
- Change only the visual indicator. Preserve tab order, keyboard shortcuts, focus restoration, VoiceOver, text carets, and selected rows. Leave macOS keyboard and accessibility settings alone.
- Test with keyboard navigation enabled. Check both preference states, Tab and Shift-Tab, pane navigation, mouse clicks, and dismissal of Settings. Verify that the preference persists after relaunch.
