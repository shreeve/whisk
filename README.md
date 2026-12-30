<p align="center">
  <img src="docs/assets/icon.svg" alt="" width="128">
</p>

<h1 align="center">Whisk</h1>

<p align="center">Copy and sync folders, fast.<br>On your Mac, over SSH, or through a Thunderbolt cable.</p>

<p align="center"><a href="https://shreeve.github.io/whisk/">Website</a> · <a href="docs/app.md">App guide</a> · <a href="#the-command">Command</a> · <a href="docs/benchmarks.md">Benchmarks</a> · <a href="CHANGELOG.md">What’s new</a></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/site/sync-dark.webp">
    <img src="docs/site/sync-light.webp" alt="Whisk on Mac with four items selected in Studio. The Sync button points to Archive." width="820">
  </picture>
</p>

Whisk is a Mac app and a command with one engine behind them.

- **Copy** adds new items at once and never replaces anything.
- **Sync** makes one folder match another. It shows every change first and keeps extra items unless you ask to delete them.
- **Between computers** it uses your own SSH login. Two Macs joined by a Thunderbolt cable use the cable, encrypted, without any setup.

## Install

The app and the command come together, for Apple silicon with macOS 27 or later.

**One-command installer**

```sh
curl -fsSL https://raw.githubusercontent.com/shreeve/whisk/main/install.sh | bash
```

**Homebrew**

```sh
brew install --cask shreeve/tap/whisk-app
```

**Download.** Get [`Whisk.dmg`](https://github.com/shreeve/whisk/releases/latest/download/Whisk.dmg), open it, and drag Whisk to Applications. This way does not put the `whisk` command on your path; the other two do.

Whisk checks for updates once a day, and **Whisk → Check for Updates…** checks now. An update replaces the app and the command together. To uninstall, run `brew uninstall --cask whisk-app`, or the installer again ending in `| bash -s -- --uninstall`. The [app guide](docs/app.md) explains the app.

## The command

```sh
whisk photos backup/                  # Copy photos into the folder backup
whisk photos notes.txt studio:stuff/  # Copy two items to another computer
whisk studio:photos .                 # Fetch a folder

whisk sync photos backup/photos       # Make backup/photos match photos
whisk sync -n photos studio:photos    # Only show what would change
whisk sync --delete photos studio:photos
```

One side can be on another computer, written `[USER@]HOST:PATH` as with `scp`. Any name that works with `ssh` works here, and a relative path starts in your home folder there. Write `./a:b` for a local name that contains a colon.

### Copy

If the destination is a folder, the items go into it. Otherwise a single item gets that name. A slash at the end makes a new folder and copies into it. A slash after a source only matters for a link to a folder: `link/` copies the folder, and `link` copies the link.

| Command | Result |
| --- | --- |
| `whisk photos backup` | `backup/photos` if `backup` is a folder, otherwise a copy named `backup` |
| `whisk photos backup/` | `backup/photos`, making `backup` if necessary |
| `whisk a.txt b.txt backup` | `backup/a.txt` and `backup/b.txt` |

A name that is already taken stays as it is, and Whisk lists it.

### Sync

`whisk sync SOURCE DEST` compares two folders and makes `DEST` match. A trailing slash makes no difference. Files of the same size and date count as unchanged, as with `rsync`. Add `--checksum` to compare contents too.

| Option | |
| --- | --- |
| `-n`, `--preview` | Show what would change, and change nothing |
| `--delete` | Delete items that are not in the source, after asking. They stay if something else could not be copied. |
| `-y`, `--yes` | Delete without asking, for scripts |
| `--only NAME` | Sync only this item at the top of the source. Repeat it for more. |
| `-c`, `--checksum` | Compare contents, even if size and date match |
| `--skip-conflicts` | Leave out items that cannot be replaced safely, such as a file where the source has a folder |

Whisk never empties a folder because the source is empty, unless a person agrees at the prompt.

### For both

| Option | |
| --- | --- |
| `--exclude NAME` | Leave out this name at every level, such as `node_modules`. Repeat it for more. |
| `--verify` | Read back every file that Whisk writes, and compare it. A clone on the same disk shares its data, so there is nothing to compare. |
| `--ssh` | Use SSH, even if there is a Thunderbolt cable |
| `-q`, `-v` | Show only problems, or list everything that was left out |
| `--json` | Print one JSON object per line |
| `-h`, `-V` | Show the help, or the version |

The app shows the matching command in its preview and its log, and **Sync → Copy Command** copies it.

### In scripts

Whisk exits with 0 if all went well, 1 if it failed, 2 if it finished but had to leave something out, and 130 if you stopped it.

With `--json`, each line has an `event`:

| Event | Fields |
| --- | --- |
| `progress` | `phase`, `items`, `bytes`, `items_done`, `bytes_done` |
| `change` | `action`, `path`, `bytes`, from a sync preview |
| `skipped` | `path`, `reason` |
| `done` | `items`, `bytes`, `elapsed_ms`, `transport` |
| `error` | `message` |

## What to expect

- **Everything comes along:** contents, hidden files, empty folders, symbolic links as written, hard links, dates, permissions, and on a Mac also tags, access rules, and other extended attributes. A disk that cannot hold a detail, such as permissions on exFAT, does without it. A Finder lock is not copied, and neither are the notes that macOS keeps for one Mac alone, such as which apps may open a file.
- **Files can change while Whisk runs.** It copies each one as it is at that moment, moves past anything that vanished, and lists what it could not copy. If a file gets shorter while Whisk reads it, the old copy stays. Sync again to pick up the rest.
- **A name always holds a complete file,** old or new. After a stop, sync again. There is nothing to clean up or repair.
- **Pipes, sockets, and devices** are never copied. Files whose contents are only in iCloud are listed, not downloaded.
- **Extras stay if something else could not be copied.** An extra item can be the only copy of a file that moved to a folder Whisk cannot read. Fix or exclude what is listed, then sync again.
- **There is no undo.** Replaced and deleted files do not go to the Trash.

### Other computers

Whisk logs in with your system’s `ssh`, so keys, aliases, and `~/.ssh/config` work as usual. It puts a small helper in `~/.local/lib/whisk` there. That happens by itself between computers of the same kind. For another kind, install the same version of Whisk there as `~/.local/bin/whisk`.

Between two Macs with a Thunderbolt cable, just use the usual name, such as `studio.local`. Whisk finds the cable, checks that it leads to the same Mac, and sends the files over an encrypted connection. If macOS does not let Whisk open that connection, it uses SSH, over the cable if possible. To allow it, turn on the app you use, such as Terminal, in **System Settings → Privacy & Security → Local Network**.

## Build

Building needs current stable Rust, a C compiler, and CMake, on macOS or Linux. The app also needs the macOS 27 SDK.

```sh
cargo build --release --locked     # target/release/whisk
macos/Scripts/build-app.sh         # dist/Whisk.app
scripts/check.sh                   # Every check
scripts/bench.zsh                  # Whisk against rsync
```

[How the engine works](docs/engine.md) · [How to release](docs/releasing.md)
