# Whisk changelog

Dates use Mountain Time.

## Unreleased

- Add local `compare`, `sync`, `mirror`, and `verify` commands and a dual-pane Mac workspace. Sync and Mirror require a reviewed plan ID to write. Mirror proposes permanent deletions. File checksums and plan IDs use XXH3-128. Folder commands have their own [JSON events](docs/design.md#reviewed-folder-jobs).
- Add the `copy` verb. **Argument compatibility:** a bare first operand named `copy`, `compare`, `sync`, `mirror`, or `verify` selects a command. Use `whisk -- NAME DEST` or `whisk ./NAME DEST` to copy such a file. Existing helper protocols, destination slash semantics, and no-replace Copy remain intact.
- Check eligible standalone numeric bridge peers against the exact address and both Macs’ Thunderbolt routes. Report the local TLS receive queue in pull events. Pinned numeric PairSync sessions continue to use direct TLS.

- Finish independent directories in parallel and check nested PairSync selections using a private folder index. The `stage-v4` helper authenticates the index before use and preserves the existing Undo fingerprint.

- Provide an optional metadata receipt and native staging check for PairSync. Its private peer handles live directory changes. Ordinary Whisk copies retain their existing behavior.

## 0.3.0 · December 19, 2026

- Whisk preserves symbolic links verbatim, including directly selected, absolute, and dangling links. Opening a copied link can lead outside the destination. The CLI and app drop the `--unsafe-links` opt-in.
- Named pipes, Unix sockets, and character and block devices are skipped and reported by type and path. The CLI emits JSON `skipped` events and the Mac app shows a clickable skip count.
- Both ends require `WHISK-8`. Pinned PairSync transfers use a separate, versioned remote helper. Standalone transfers keep using `~/.local/bin/whisk`.

## 0.2.2 · December 19, 2026

- Directory copies skip named pipes (FIFOs) without opening them or interrupting the transfer.
- Whisk refreshes private 0.2.0 and 0.2.1 helpers on matching systems. Update Whisk on both Macs if you use Homebrew or manage the helper yourself.

## 0.2.1 · December 17, 2026

- Fixed an archive header error that caused transfers of files 8 GiB or larger to fail and PairSync to fall back to rsync.
- Increased the Thunderbolt receive buffer to keep transfers moving during brief disk stalls.
- Added automatic updates for private 0.2.0 helpers on matching systems. For Homebrew-managed helpers, update Whisk on both Macs.
- Added **Check for Updates** to preview builds and signed the Sparkle update feed.

## 0.2.0 · December 17, 2026

- Added multi-item copies to the command line and PairSync. Whisk sends files and folders together in one stream.
- Added automatic Thunderbolt detection when connecting by SSH name. Whisk checks the cable route on both Macs.
- Added drag-and-drop copying, destination review, and live transfer speeds to the Mac app.
- Added `--json` progress reports so PairSync can show the active file, file count, and bytes transferred.

## 0.1.0 · December 16, 2026

- Introduced the `whisk` command for local and SSH copies. Whisk stages each copy and refuses to overwrite existing items.
- Added direct TLS 1.3 transfers over link-local connections such as Thunderbolt Bridge.
- Added `--exclude` to skip items by name. Whisk skips unsafe symbolic links by default.
- Shipped a signed, notarized Mac app with the bundled command, Homebrew installation, and Sparkle updates.
