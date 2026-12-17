# Whisk

- Keep both Rust binaries independently buildable. Preserve stream order across worker counts and batch sizes.
- Run `cargo test --locked` and `./scripts/check.zsh` on disposable fixtures. Never use a real backup or an active source tree for tests.
- Keep machine identifiers, credentials, private paths, archives, and local notes out of commits.
- Check every pipeline stage. Distinguish compression integrity, archive listing, and an independently compared restore.
- Keep benchmark results with the project. Time complete transfers through receiver acknowledgment and measure verification separately.
- Follow [the copy design](docs/design.md) for destination slashes, SSH aliases, and remote paths.

## macOS keyboard focus

Use `:focus-visible` behavior throughout the app. Hide focus rings after mouse clicks, show a subtle outline for keyboard navigation, and preserve keyboard focus and accessibility.

- Keep indicators off by default until the user opts in. Remember the preference across launches and apply it consistently to windows, sheets, and dialogs.
- Preserve tab order, keyboard shortcuts, focus restoration, text carets, selection, and VoiceOver. Leave macOS keyboard and accessibility settings alone.
- Test both preference states with Tab, Shift-Tab, mouse clicks, and sheet dismissal.
