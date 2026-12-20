<p align="center">
  <img src="docs/assets/whisk.png" alt="" width="200">
</p>

<h1 align="center">Whisk</h1>

<p align="center">Copy over SSH or locally. Compare, sync, mirror, and verify local folders.</p>

The [published 0.3.0 release](#whisk-030) provides Copy. For the folder commands and dual-pane Mac app, [build this checkout](#build-from-source). Check `./target/release/whisk --help` for `sync|mirror` before trying the examples. A copy-only executable can interpret a command name as a source file.

## Copy

```sh
whisk photos backup/
```

With one source, a trailing slash on the **destination** appends the source name. Leave it off to choose the exact name of the copy.

| Command | Result |
| --- | --- |
| `whisk photos backup/` | Creates `backup/photos` inside the existing `backup` directory. |
| `whisk photos vacation` | Creates `vacation` containing the files from `photos`. |
| `whisk report.pdf archive/annual.pdf` | Copies and renames one file inside `archive`. |

The parent directory must exist. Copy refuses to merge or overwrite an existing target. A slash on the source requires a directory and leaves the layout unchanged. The development CLI also accepts `whisk copy SOURCE DEST`. Prefix a first source named `copy`, `compare`, `sync`, `mirror`, or `verify` with `./` or use `whisk -- SOURCE DEST`.

## Review two folders

Choose two existing, separate local folders. The first is the source. Folder commands operate on **contents**, including hidden items, regardless of trailing slashes.

```sh
./target/release/whisk compare photos backup/photos
./target/release/whisk sync --dry-run --checksum photos backup/photos
```

`sync` proposes additions, updates, and metadata repairs. It keeps destination-only items. `mirror` also proposes removing destination-only items. Both preview by default. Check the direction and every change, especially `delete`. **Stop other writers. Updates can replace newer files. There is no Undo.**

To authorize that exact preview, replace `PLAN_ID` with its 32-character ID. Keep the command, paths, and comparison options the same.

```sh
./target/release/whisk sync --apply PLAN_ID --checksum photos backup/photos
./target/release/whisk verify photos backup/photos
```

The default comparison uses size and modification time for regular-file contents. Same-size edits with a restored timestamp can escape that check. `--checksum` and `verify` read every in-scope regular file with **XXH3-128**. This detects accidental changes in trusted folders. It offers no protection against deliberate collisions. Verify exits nonzero for differences, including extras retained by Sync, skips, and errors. Repeat `--exclude NAME` to protect exact basenames on both sides.

In **Folders** on the Mac, choose both folders, set the direction with the arrows, and use **Compare**, **Verify**, **Preview Sync**, or **Preview Mirror**. The review covers both entire folders. Selecting a row shows its full path. Mirror requires an additional confirmation. Use **Copy & SSH** for new targets, exact copy exclusions, or remote transfers.

See [supported metadata and interruption recovery](docs/verification.md#reviewed-folder-jobs) before using folder commands on important data. Use a separate backup.

## Copy several items at once

Put the destination last. Whisk sends all the sources in one ordered stream, even if they come from different folders.

```sh
whisk photos notes.txt projects/code backup/
whisk photos notes.txt projects/code studio:backup/
whisk studio:photos studio:notes.txt studio:projects/code restored
```

With multiple sources, the destination is a directory. Each item keeps its last name, so the first command creates `backup/photos`, `backup/notes.txt`, and `backup/code`. A final slash requires an existing directory. Without the slash, Whisk can also create the directory. On a pull, repeat the same SSH host for each source.

Whisk rejects duplicate names and existing children before copying. It stages the whole batch before publication. A new directory appears in one rename. In an existing directory, each item appears in a separate no-replace rename. If publication is interrupted, some items may already be present.

## Whisk 0.3.0

[Whisk 0.3.0](https://github.com/shreeve/whisk/releases/tag/v0.3.0) preserves symbolic links as written, including absolute and broken links. A copied link can lead outside the destination. Remove `--unsafe-links` from scripts. Named pipes, Unix sockets, character devices, and block devices are skipped and reported.

For standalone transfers, update managed Whisk installations on both Macs to protocol 8. Check `whisk --version` to see which copy your shell runs. PairSync 0.14.0 includes its own CLI and uses a separate helper on the peer.

## Install on macOS

On Apple silicon with macOS 13 or later, install the signed, notarized release through Homebrew.

```sh
brew install --cask shreeve/tap/whisk
whisk --version
```

The cask installs Whisk in Applications and links its command into Homebrew’s bin directory. Open **Whisk → Check for Updates…** to update both through Sparkle. Automatic checks run while the app is open. If you also have a standalone copy, `command -v whisk` shows which one your shell runs.

### Copy with the Mac app

Drag a file or folder onto **Source** and a folder onto **Destination**. Or choose **SSH** on either side and enter a known host and path. The app needs an SSH login that works without prompting. The command line still supports interactive SSH.

SSH paths default to **Home**. Enter `Photos/` or `~/Photos/` for a folder under the remote account’s home. Select **Absolute** before entering a path like `/Volumes/Backup/`. A trailing slash copies into an existing folder. Without it, Whisk creates the exact name you entered.

Click **Review** to check both machines and the full path Whisk will create. Whisk checks local paths at review time. It connects and checks remote paths only after you choose **Copy**. Existing targets are never replaced.

**Options** accepts exact names to exclude. In 0.3.0, click the skipped count after a copy to see the path and type of each skipped file. **Copy Command** copies an equivalent shell command. The window shows the selected route, elapsed time and throughput, including after the copy completes.

## Build from source

Build with current stable Rust, Cargo, a C compiler, and CMake on macOS or Linux. Whisk is one executable. Local copies require no external tools. Remote copies use the system SSH client.

```sh
cargo build --release --locked --bin whisk
./target/release/whisk --help
```

For the Mac app, run `./scripts/build-dev-macos.sh` with Xcode installed. It prints the path of an ad hoc signed **Whisk Dev.app** under `target/`. The development bundle has separate preferences and no update feed. It contains the matching CLI. Linux folder jobs require `openat2` (kernel 5.6 or later) and filesystem support for the requested atomic renames.

Run a disposable example from the checkout.

```sh
demo=$(mktemp -d)
mkdir "$demo/photos" "$demo/backup"
echo 'hello' > "$demo/photos/note"
./target/release/whisk "$demo/photos" "$demo/backup/"
diff -r "$demo/photos" "$demo/backup/photos"
```

Use `-q` for warnings and errors only or `-v` for paths and local queue or remote transport details. Progress goes to the terminal on stderr. The final summary counts regular file data once per hard-link group. Use `--` before names starting with a dash and `./` before local names like `./a:b`.

### Read progress from another program

Run `whisk --json SOURCE... DESTINATION` for one JSON object per line on stdout. Keep stderr open for SSH diagnostics and warnings. See [transfer events](docs/design.md#transfer-events) for the fields and completion rules.

## What gets copied

Whisk includes hidden files and empty directories. It preserves regular file contents, hard links within the tree, symbolic links, ordinary permission bits, and modification times to the precision of the destination filesystem. A symbolic link selected directly is copied as a link. The source should stay still during the copy.

Whisk preserves symbolic links as written, including absolute links and links to missing targets. It creates links last and never follows their targets during the copy. Opening a link later can take you outside the destination. Whisk skips named pipes (FIFOs), Unix sockets, character devices, and block devices. The completion report lists their types and paths. With `--json`, each skipped entry produces a `skipped` event before `complete` and contributes no copied entries or bytes.

To copy selected siblings in a single stream, pass exact top-level names on standard input with `--files-from0`. Each name must end in a NUL byte. This option takes a single source directory. An empty list, a duplicate, a slash, or a missing name stops the copy. Only selected directories are traversed. The same syntax works for a pull.

```sh
printf '%s\0' Code Photos | whisk --files-from0 Data studio:NewData
printf '%s\0' Code Photos | whisk --files-from0 studio:NewData Restored
```

Use `--exclude NAME` to skip every matching file or directory inside the source. Names match exactly at any depth. Repeat the flag for multiple names.

```sh
whisk --exclude .rip --exclude node_modules project studio:project
```

Whisk stages the result beside the target. Publication requires both endpoints to succeed and the filesystem to support an atomic rename without replacement. The [verification guide](docs/verification.md) covers metadata limits, independent comparisons, and interrupted transfers.

## Copy over SSH

Use the same host name or alias that works with `ssh`. Relative remote paths start in the account's home directory.

```sh
whisk photos studio:backup/
whisk studio:photos backup/
whisk report.pdf user@studio:/data/annual.pdf
```

OpenSSH handles authentication, prompts and host-key verification. Put custom settings in `~/.ssh/config`. Whisk uses batch mode when stdin is not a terminal.

Whisk installs or reuses `~/.local/bin/whisk` on the remote host. The 0.3.0 CLI requires a protocol 8 helper. Whisk can replace an incompatible standalone Whisk executable. It refuses to replace symlinks, so update a managed helper separately or use a matching client. The account must allow commands and execution of the helper. Matching systems reuse the local binary. For a different OS or CPU, provide a compatible build beside the local executable (for example, `whisk-linux-x86_64`) or install it on the host. See [SSH setup](docs/design.md#ssh-authentication-and-setup).

### Direct transfers over Thunderbolt

Use the other Mac’s normal SSH name, such as `whisk -v photos studio.local:photos`. Whisk looks for an active Thunderbolt Bridge on both Macs, verifies the routes and binds the encrypted data connection to the cable. SSH keeps the original login. You can also specify a bridge IPv4 address. Whisk automatically tries direct TLS 1.3 for directories and files of at least 8 MiB on IPv4 link-local connections. SSH handles setup and confirms the result. Use `-v` to see which transport ran.

```sh
whisk -v photos 169.254.10.20:backup/
```

With `WHISK_TRANSPORT=auto` (the default), Whisk can fall back to SSH before sending data. Set `WHISK_TRANSPORT=ssh` for SSH only, or `WHISK_TRANSPORT=direct` to require direct TLS on a link-local, private or loopback IPv4 address. The remote host must allow an incoming TCP connection on a temporary port. See [benchmarks](docs/benchmarks.md#automatic-thunderbolt-selection-by-hostname) and [how it works](docs/design.md#direct-tls-data-path).

If the Mac app reports SSH while the command uses Thunderbolt, check the transfer details. For a local network error, check **System Settings → Privacy & Security → Local Network** for the app that started the copy. macOS can apply different [local network permissions](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy) to an app and to a Terminal command.

Remote-to-remote copies and ignore files are planned.

## Development

Start with [HANDOFF.md](HANDOFF.md) for the source map, integration contracts, and test matrix. See the [macOS release guide](docs/releasing.md) for packaging, signing and updating the Homebrew cask.

Eight readers build one ordered tar/PAX stream. A bounded queue feeds a Rust receiver with up to four concurrent writers. Single files stream directly through the decoder. The [sender](src/sender.rs) and [ring](src/ring.rs) also power two Cargo examples, [`ptar`](examples/ptar.rs) and [`ring`](examples/ring.rs). See the [benchmarks](docs/benchmarks.md) for measurements and reproduction steps.

```sh
cargo test --locked
./scripts/check.zsh
python3 -B scripts/check-json.py
python3 -B scripts/check-ssh.py
```

The zsh script builds the release CLI and examples, then checks archive compatibility with zstd and system tar. Both Python checks use that CLI and require OpenSSH client and server tools for a disposable loopback server.
