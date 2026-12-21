# Whisk changelog

Dates use Mountain Time.

## Unreleased

- Whisk 0.4.0 provides [reviewed Copy, Update, and Mirror](docs/engine.md) through Rust and a C interface for PairSync. One destination writer handles local storage, authenticated SSH, and verified Thunderbolt TLS. Standalone addition-only copy uses `WHISK-8`. The private `pairsync/0.4.0/engine-11` peer requires matching support for comparison and preparation progress and a job-specific response confirming a clean stop before publication. Match the static library and helper at build time.
- Check private hard-link names created ahead of their review batch during cancellation. Preserve uncertain objects. Interrupt stalled SSH and Thunderbolt transfers on cancellation.

- Publish a single new owner-writable directory by exclusive root rename, including linked files, across Copy, Update, and Mirror. Compare selected source aliases against the destination group and require every destination name for changes. Check all private names and directory inventories, restore directory metadata, and seal late source withdrawals before activation. PairSync packages only the private `whisk-engine` entry point.

- Stage additions, exchange reviewed replacements, apply metadata-only changes, and remove explicitly authorized extras after validating the live source. Require independent empty-source consent. Keep uncertain displaced objects. Private development journals use checksummed records with parent identities and directory metadata. Complete or inspect outstanding development jobs with the build that created them.

- Support sparse extents, hard-link groups, macOS ACLs, supported file flags, extended attributes, streamed resource forks, and optional content verification. Leave security provenance under local OS management.

- Stage small local and remote files and verify installed contents in bounded batches with up to four workers. Retry an eligible in-place edit once during staging. Report unstable files skipped before publication as `changed source`. Page through all skipped paths and types from the receipt handle.

- Allow explicit acknowledgment of a fully accounted interrupted Copy. Keep staged objects for inspection and require a fresh review for subsequent work.

- Reviewed local Copy leaves both data directories unlocked. Skip sources that disappear after review, reduce entry and byte totals, and report the skipped names. Serialize access to the private recovery journal.

- Preserve literal symbolic links in reviewed additions. Report skipped named pipes, Unix sockets, character devices, and block devices by type and path. Include their count in the CLI text summary. JSON events retain their existing fields.

- Retain version evidence and spill large reviews into anonymous storage. Seek directly to review pages by action. Inspect a local or remote interruption by job ID. Release the recovery lock when the job ends, even if a duplicate descriptor remains open.

- Compare with Quick Mode or staged XXH3-128 checks, exact selections, protected paths, and per-job cancellation. Review rows report decisions and logical I/O. Recycle bounded transport buffers across files, and pipeline ordered payload requests.

## 0.3.0 · December 19, 2026

- Whisk preserves symbolic links verbatim, including directly selected, absolute, and dangling links. Opening a copied link can lead outside the destination. The CLI and app drop the `--unsafe-links` opt-in.
- Named pipes, Unix sockets, and character and block devices are skipped and reported by type and path. The CLI emits JSON `skipped` events and the Mac app shows a clickable skip count.
- Both ends require `WHISK-8`. Pinned PairSync transfers use a separate, versioned remote helper. Standalone transfers keep using `~/.local/bin/whisk`.

## 0.2.2 · December 19, 2026

- Directory copies skip named pipes (FIFOs) without opening them or interrupting the transfer.
- Whisk refreshes private 0.2.0 and 0.2.1 helpers on matching systems. Update Whisk on both Macs if you use Homebrew or manage the helper yourself.

## 0.2.1 · December 17, 2026

- Fixed an archive header error that caused transfers of files 8.589934592 GB or larger to fail and PairSync to fall back to rsync.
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
