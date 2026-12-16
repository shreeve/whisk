# Whisk

Copy a file or directory to a new local path with one command.

```sh
whisk photos backup/
```

A trailing slash on the **destination** appends the source name. Leave it off to choose the exact name of the copy.

| Command | Result |
| --- | --- |
| `whisk photos backup/` | Creates `backup/photos` inside the existing `backup` directory. |
| `whisk photos vacation` | Creates `vacation` containing the files from `photos`. |
| `whisk report.pdf archive/annual.pdf` | Copies and renames one file inside `archive`. |

The parent directory must exist. Whisk refuses to merge or overwrite an existing target. A slash on the source requires a directory and leaves the layout unchanged.

## Try it

Build with Rust and Cargo on macOS or Linux. The copy runs inside a single executable. It needs no external tar, compression tool, or helper process.

```sh
cargo build --release --locked --bin whisk
./target/release/whisk --help
```

Run a disposable example from the checkout.

```sh
demo=$(mktemp -d)
mkdir "$demo/photos" "$demo/backup"
echo 'hello' > "$demo/photos/note"
./target/release/whisk "$demo/photos" "$demo/backup/"
diff -r "$demo/photos" "$demo/backup/photos"
```

Use `-q` for errors only or `-v` for paths and queue statistics. Progress goes to the terminal on stderr. The final summary counts regular file data once per hard-link group. Use `--` before names starting with a dash and `./` before local names like `./a:b`.

## What gets copied

Whisk includes hidden files and empty directories. It preserves regular file contents, hard links within the tree, safe relative symlinks, ordinary permission bits, and modification times to the precision of the destination filesystem. Select a regular file or a real directory as the source. The source should stay still during the copy.

Whisk stages the result beside the target. Publication requires both endpoints to succeed and the filesystem to support an atomic rename without replacement. The [verification guide](docs/verification.md) covers metadata limits, independent comparisons, and interrupted transfers.

**Local copies only.** SSH provisioning, direct network transport, compression, filtering, and remote-to-remote copies are planned in the [design](docs/design.md). Remote operands fail before Whisk changes either endpoint.

## Development

Eight readers build one ordered tar/PAX stream. A bounded queue feeds a single Rust receiver. The [sender](src/sender.rs) and [ring](src/ring.rs) also power two standalone benchmark programs, `ptar` and `ring`. See the [benchmarks](docs/benchmarks.md) for measurements and reproduction steps.

```sh
cargo test --locked
cargo build --release --locked --bins
./scripts/check.zsh
```

The final command uses zsh, zstd, and system tar to check compatibility independently of Whisk's receiver.
