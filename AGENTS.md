# Whisk

Read [HANDOFF.md](HANDOFF.md) for the current release, development status, and test commands. Check `git status -sb` before editing. Preserve work already in progress. Keep one shared `main` branch. Obtain owner approval before publication, tagging, or release.

## Transfer invariants

- Build one Rust CLI, `whisk`. Keep the `ptar` and `ring` Cargo examples buildable against the same library. Preserve stream order across worker counts and batch sizes.
- Ship one Mac app from `macos/` against the same library. Keep `whisk` (public command), `whisk-engine` (private helper), and `WhiskApp` as separate executables. `Whisk` and `whisk` are one name on a standard Mac disk.
- Follow [the copy design](docs/design.md) for destination slashes, exact selection, SSH paths, staging, and no-replace publication. Never follow a symlink found during the walk or open a special file for its payload.
- Keep SSH authentication and helper setup separate from the encrypted data route. Fail closed on a lost pinned connection. Never retry a partially transmitted stream automatically.
- Treat the bootstrap protocol, CLI options, and JSON events as shared interfaces. Check both endpoints and the Mac app when changing them. Document incompatible changes in [CHANGELOG.md](CHANGELOG.md).

## Verification

- Use disposable fixtures. Never test on a real backup or active source tree. Keep host identifiers, credentials, private paths, archives, and local notes out of commits.
- Run the [checks for the affected components](HANDOFF.md#run-the-checks). Check both push and pull after transport changes. Verify restored bytes, links, and metadata independently of the transfer report.
- Keep anonymized measurements in [docs/benchmarks.md](docs/benchmarks.md). Time through receiver acknowledgment, measure verification separately, and distinguish file rates from wire rates. Label prototypes and historical builds.
- Keep the CLI guide, design, verification steps, and handoff consistent. Preserve historical release notes. Follow [website/README.md](website/README.md) for changes to the public site.

## Mac app checks

Read the [maintainer guide](macos/HANDOFF.md). Use a logged-in Apple silicon Mac with the macOS 27 SDK, Swift 6, Rust, and CMake. Run `macos/Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors` for transfer changes. On shared build Macs, serialize heavy work through Ripsaw, e.g. `~/.local/bin/ripsaw run -j whisk:check --max-job 1 -t 20m -- <command>`. Physical peer and foreground checks need a trusted test Mac or a quiet desktop.

## Mac app transfer rules

- Keep direction separate from the action. An empty selection always requires whole-folder confirmation. Copy authorizes additions only. Keep extras by default and require review for deletions and type replacements.
- Skip and report source FIFOs, Unix sockets, character devices, and block devices. Protect the corresponding destination paths and their children.
- Keep the approved scope, identity checks, private staging, recovery lock, staging and metadata checks, and receiver receipt intact. Preserve existing recovery archives and private slots, including those created by PairSync. Require fresh inspection and explicit confirmation to acknowledge an interruption. Never authorize a deletion from a cached comparison. Stop on ambiguity. Never retry a write on another route after publication starts.

## macOS keyboard focus

Use `:focus-visible` behavior throughout the app. Hide focus rings after mouse clicks, show a subtle outline for keyboard navigation, and preserve keyboard focus and accessibility.

- Keep indicators off until the user enables **Settings → General → Show keyboard focus**. Remember the choice across launches and apply it to windows, sheets, dialogs, and file lists.
- Preserve tab order, keyboard shortcuts, focus restoration, text carets, selection, and VoiceOver. Leave macOS keyboard and accessibility settings alone.
- Test both preference states with Tab, Shift-Tab, mouse clicks, and sheet dismissal.
