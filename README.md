# Whisk

Whisk is a pair of Rust tools for moving directory trees quickly. It reads files in parallel, packs them into one ordered tar stream, and buffers writes so a slow disk can catch up.

| Tool | What it does |
| --- | --- |
| [`ptar`](src/bin/ptar.rs) | Walks a tree in sorted order and reads several files at once. Writes a standard tar stream to stdout. |
| [`ring`](src/bin/ring.rs) | Relays bytes from stdin to stdout through a bounded queue. Reports throughput and wait times on stderr. |

The tools work locally on macOS and Linux. The planned [`whisk SOURCE DESTINATION` command](docs/design.md) will handle remote copies over SSH. This repository builds `ptar` and `ring` only.

## Try it

Use Rust 1.74 or later with Cargo. Both programs use only the standard library. The restore check also needs zsh, zstd, and system tar.

```sh
cargo build --release
cargo test
./scripts/check.zsh
```

The check builds a temporary tree, compares the output of one and four workers byte for byte, and restores a compressed archive. It checks hard links, symlinks, long names, Unicode, newlines, and empty directories.

To inspect an archive of this project's source without writing it to disk, run this from the repository root in Bash or zsh.

```sh
set -o pipefail
./target/release/ptar -j 4 src | ./target/release/ring -m 16m | tar -tf -
```

## What the measurements show

On one Mac, reading 308,102 entries into a tar stream took **31.45 seconds with one worker** and **12.48 seconds with eight**. With compression and an external SSD, the best run wrote 25.55 GB in 27.68 seconds. That timing excludes restore verification. See the [measurements and reproduction steps](docs/benchmarks.md) for the full series.

**Use a stable source and keep the original.** The archive omits extended attributes, resource forks, ACLs, and file flags. Read the [restore guide](docs/verification.md) before relying on a copy.
