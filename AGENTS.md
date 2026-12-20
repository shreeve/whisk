# Whisk

Read [HANDOFF.md](HANDOFF.md) for the current release, development status, and test commands. Check `git status -sb` before editing. Preserve work already in progress. Keep one shared `main` branch. Obtain owner approval before publication, tagging, or release.

## Transfer invariants

- Build one Rust CLI, `whisk`. Keep the `ptar` and `ring` Cargo examples buildable against the same library. Preserve stream order across worker counts and batch sizes.
- Follow [the copy design](docs/design.md) for destination slashes, exact selection, SSH paths, staging, and no-replace publication. Never follow a symlink found during the walk or open a special file for its payload.
- Keep SSH authentication and helper setup separate from the encrypted data route. Fail closed on a lost pinned connection. Never retry a partially transmitted stream automatically.
- Treat the bootstrap protocol, CLI options, and JSON events as shared interfaces. Check both endpoints, the Mac app, and PairSync compatibility when changing them. Document incompatible changes in [CHANGELOG.md](CHANGELOG.md).

## Verification

- Use disposable fixtures. Never test on a real backup or active source tree. Keep host identifiers, credentials, private paths, archives, and local notes out of commits.
- Run the [checks for the affected components](HANDOFF.md#run-the-checks). Check both push and pull after transport changes. Verify restored bytes, links, and metadata independently of the transfer report.
- Keep anonymized measurements in [docs/benchmarks.md](docs/benchmarks.md). Time through receiver acknowledgment, measure verification separately, and distinguish file rates from wire rates. Label prototypes and historical builds.
- Keep the CLI guide, design, verification steps, and handoff consistent. Preserve historical release notes. Follow [website/README.md](website/README.md) for changes to the public site.

## macOS keyboard focus

Use `:focus-visible` behavior throughout the app. Hide focus rings after mouse clicks, show a subtle outline for keyboard navigation, and preserve keyboard focus and accessibility.

- Keep indicators off by default until the user opts in. Remember the preference across launches and apply it consistently to windows, sheets, and dialogs.
- Preserve tab order, keyboard shortcuts, focus restoration, text carets, selection, and VoiceOver. Leave macOS keyboard and accessibility settings alone.
- Test both preference states with Tab, Shift-Tab, mouse clicks, and sheet dismissal.
