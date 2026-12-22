# Whisk changelog

Dates use Mountain Time.

## Unreleased

### Mac app

- PairSync is now the Whisk app. Browse two folders side by side, copy, sync, and mirror with a preview. The earlier copy window is retired. The app requires macOS 27; Whisk 0.3.0 remains available for macOS 13 to 26.
- Import PairSync's settings and unresolved jobs on first launch. Keep using its recovery folders. Ask before the first direct Copy.
- Start each folder in a new list. Reusing the old one could leave a pane blank after quick folder changes.
- Copy new items in one step, without a preview, confirmation, or stages. On one APFS volume, clone whole folders where a clone keeps everything. Copying 60,000 small files in deep folders took under 2 seconds, against 23 or more for `rsync -a`. Turn on **Confirm before copying new items** to see the names first.
- Sync folders on this Mac and its drives in one pass. Copy each file as it is, move past anything that vanished or cannot be read, and list what was skipped. Nothing to recover after a stop: sync again. **Verify contents after transfer** still uses the staged method.
- Copy and sync between Macs in one pass too, with no working folder on the other Mac and no job to clear after a stop. Between two busy Macs on one Thunderbolt cable, sending 60,000 small files over SSH took 3.9 seconds, against 20 for `rsync -a`. Repeating the sync unchanged took 0.5 seconds, against 1.4. Fetching 4 GB in four files over the direct connection took 1.6 seconds, against 34. Requires the matching engine-15 helper, which Whisk installs by itself.
- Say so when a drive disappears during a sync, instead of listing its items as skipped.
- Compare local folders with every core. In Quick Mode, a file with the same size and date needs no further check unless its original changed in some other way since the copy was made. Repeating a sync of 60,000 unchanged files takes 0.4 seconds, against 1.6 for `rsync -a`. A 60,000-file backup with changes went from 41.5 to 3.2 seconds, against 13.
- Show progress and results in one bar that keeps its height, so the file lists no longer move. SSH jobs fill one progress bar from start to finish.
- Open the preview of a whole folder without asking first. Option-click still asks. If items are checked only in the receiving folder, ask which was meant.
- Move a backup of a protected folder, such as Documents, to the Trash. Leave the original in your home folder alone. **Delete Extras** can remove such a backup too.
- Sync to and from a home folder over SSH, or the top of a drive. Whisk’s own recovery folder there no longer blocks the job, and is never copied or deleted.
- Name what is being checked, and any folder that holds up a comparison for two seconds.
- Say **Everything matches** when there is nothing to do, without opening a preview. Previews list only the differences, with a count of items already the same.
- Describe results in plain words, such as items added, replaced, or given new dates. **Show in Finder** opens the destination.
- Fill the progress bar while rechecking reviewed items, and replace the moving bar when a total is known.
- Drop Finder items on the source pane to select them, or a folder on the destination pane to open it.
- Include the `whisk` command, the app, and the private helper in one signed bundle. New icon.
- Start copying a single new writable folder as Whisk discovers files. Show the processed bytes and growing item count, then reveal the folder in one step after checks. This applies to copies with **Verify contents after transfer** on.
- Check for the first copied bytes more frequently so short folder copies can show progress before final checks.
- Speed up Update and Mirror previews on local APFS and remote folders by checking the first and last blocks of several large files concurrently. Each file that passes these checks still gets a full comparison.
- Distinguish Copy from Sync in the result and log. Show the number of copied items on success and retain uncertainty counts for interrupted jobs.
- Label Copy preparation **Scanning source**. Offer **Update Details** on a complete preview containing only metadata changes. Choosing **Sync** approves the reviewed replacements. Only deletions, skipped conflicts, and an empty source need another checkbox. Choose to delete or keep extras in the open preview. Quick Mode and the default for extras stay in the main window.
- Keep Whisk open if an SSH upload stops when the receiver runs out of space. Preserve the selection and require receiver confirmation before reporting an unchanged destination.
- If the direct Thunderbolt connection cannot be opened, use SSH and explain in the log how to allow it.
- Keep skipped-item history available after closing the inspection sheet or removing a completed receipt.
- Inspect recovery evidence and logical sizes by path. Explicitly archive an eligible interruption, or remove a verified completed receipt.
- Choose **Skip Conflicts & Review…** to compare again, protect affected items, and confirm the remaining changes.
- Publish eligible new folders in one step each, even when you also select matching files during Update or Mirror.
- Check a lost reply without downloading a detailed report. Keep recovery actions behind a fresh inspection.
- Sample progress immediately and time the job from selection through the refreshed listing, pausing for confirmation and review.
- Interrupt stalled network transfers on cancellation. Remove a failed attempt from unresolved jobs only after confirmed cleanup, and retain the diagnostic in the log.
- Show comparison and preparation counts, distinguish skipped special files from source changes, and treat folder links as literal links in both panes.
- The app links the Rust engine for local, SSH, and verified Thunderbolt jobs. The app includes a private SSH peer. A single new owner-writable folder appears in one step, including hard-linked files. An unselected source alias no longer causes a conflict on the next sync.
- Preserve Hidden and No Dump while leaving document tracking and storage compression to macOS. Copy Desktop-style protected folders and verify short sparse gaps after APFS writeback.
- Quick Mode trusts matching sizes and precise modification times. Turn it off to detect same-size edits with restored timestamps. Delete Extras requires a reviewed deletion count. Changing either setting, verification, or the data route dismisses pending transfer prompts and previews.
- Filter a large preview by action without loading every row into the app. Applying the review still covers the full approved selection.
- Show transfer phases, adjusted totals, and skipped paths and types. Inspect interrupted jobs by ID and confirm before releasing a recovery lock.
- Synchronization requires neither rsync nor SFTP. New jobs have no Undo or automatic preimage archive. Existing archives remain available. Keep a separate backup before replacing or removing items.

### Engine and command line

- Return a broken SSH pipe as an error to native macOS clients. On a full disk or quota, check the open partial file before cleanup. Read a final job-specific receiver diagnostic even when the upload stops mid-file.
- Explain unreachable Thunderbolt data routes in PairSync, retain the operating system error, and show how to choose SSH manually.
- Reconcile both inodes after interrupted linked replacements. Keep skipped paths readable after cancellation and receipt disposal without retaining recovery permissions.
- Start a single new writable folder Copy with a root approval. Discover descendants on the source host while staging in private storage. Publish by exclusive rename after a complete inventory and validation. Report growing counts and preserve an interrupted scan for read-only inspection.
- Enforce inventory-only Copy reviews on the source helper. Reserve comparison digests for Update and Mirror.
- Reject separate in-place metadata and verification requests during Copy. Keep optional verification in the approved file transfer.
- Compare short ranges of large files concurrently during local APFS and remote Update and Mirror reviews. Keep large whole-file reads sequential.
- Join every comparison worker on failure so a later worker panic cannot mask a cancellation or an earlier comparison error.
- Recheck the source endpoint after validating a sealed folder so a moved source parent stops publication.
- Check and remove independent private files with up to four workers when stopping a large streaming Copy. Recheck the recovery path and private containers for every removal. Preserve the preparation if a container moves or a staged file changes.
- Receive the complete directory or symlink metadata reply before creating the private name, so a disconnect during that reply leaves no unrecorded slot.
- Whisk 0.4.0 provides [reviewed Copy, Update, and Mirror](docs/engine.md) through Rust and a C interface for PairSync. One destination writer handles local storage, authenticated SSH, and verified Thunderbolt TLS. Standalone addition-only copy uses `WHISK-8`. The private `pairsync/0.4.0/engine-14` peer requires matching request, summary, streaming, progress, and recovery frames. Match the static library and helper at build time.
- Check private hard-link names created ahead of their review batch during cancellation. Preserve uncertain objects. Interrupt stalled SSH and Thunderbolt transfers on cancellation.
- Publish up to 128 independent new writable folders in review order. Account for a stop between renames, including a source folder that disappears after its sibling arrives.
- Keep whole-folder publication when Update or Mirror also selects unchanged regular files.
- Inspect affected paths and retained storage. Preserve all interrupted data when releasing a reviewed lock. Retire completed receipts only with explicit consent and fresh evidence.
- Confirm a lost reply with a read-only receipt check. Recheck the journal identity and keep skipped paths available without storing a detailed report.
- Review a reduced scope after skipping conflicts. Protect affected descendants and aliases. Batch remote Mirror absence checks, and overlap small installs within mixed file batches.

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
