# Whisk

- Keep both Rust binaries independently buildable. Preserve stream order across worker counts and batch sizes.
- Run `cargo test --locked` and `./scripts/check.zsh` on disposable fixtures. Never use a real backup or an active source tree for tests.
- Keep machine identifiers, credentials, private paths, archives, and local notes out of commits.
- Check every pipeline stage. Distinguish compression integrity, archive listing, and an independently compared restore.
- Keep benchmark results with the project. Time complete transfers through receiver acknowledgment and measure verification separately.
- Follow [the copy design](docs/design.md) for destination slashes, SSH aliases, and remote paths.
