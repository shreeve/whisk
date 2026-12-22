# PairSync changelog

Dates use Mountain Time. Development builds use the date the version first appeared in Git.

## Unreleased

- Start copying a single new writable folder as Whisk discovers files. Show the processed bytes and growing item count, then reveal the folder in one step after checks. Requires the matching engine-13 helper.
- Check for the first copied bytes more frequently so short folder copies can show progress before final checks.
- Speed up Update and Mirror previews on local APFS and remote folders by checking the first and last blocks of several large files concurrently. Each file that passes these checks still gets a full comparison.
- Distinguish Copy from Sync in the result and log. Show the number of copied items on success and retain uncertainty counts for interrupted jobs.
- Label Copy preparation **Scanning source**. Offer **Update Details** on a complete preview containing only metadata changes, with the no-writers requirement visible.
- Keep PairSync open if an SSH upload stops when the receiver runs out of space. Preserve the selection and require receiver confirmation before reporting an unchanged destination.
- If the Thunderbolt data connection reports an unreachable host or network, show the system error, what to check, and how to choose SSH manually.
- Keep skipped-item history available after closing the inspection sheet or removing a completed receipt.
- Inspect recovery evidence and logical sizes by path. Explicitly archive an eligible interruption, or remove a verified completed receipt.
- Choose **Skip Conflicts & Review…** to compare again, protect affected items, and confirm the remaining changes.
- Publish eligible new folders in one step each, even when you also select matching files during Update or Mirror.
- Check a lost reply without downloading a detailed report. Keep recovery actions behind a fresh inspection.
- Sample progress immediately and time the job from selection through the refreshed listing, pausing for confirmation and review.
- Interrupt stalled network transfers on cancellation. Remove a failed attempt from unresolved jobs only after confirmed cleanup, and retain the diagnostic in the log.
- Show comparison and preparation counts, distinguish skipped special files from source changes, and treat folder links as literal links in both panes.
- PairSync links Whisk 0.4.0 for local, SSH, and verified Thunderbolt jobs. The app includes a private SSH peer. A single new owner-writable folder appears in one step, including hard-linked files. An unselected source alias no longer causes a conflict on the next sync.
- Preserve Hidden and No Dump while leaving document tracking and storage compression to macOS. Copy Desktop-style protected folders and verify short sparse gaps after APFS writeback.
- Quick Mode trusts matching sizes and precise modification times. Turn it off to detect same-size edits with restored timestamps. Delete Extras requires a reviewed deletion count. Changing either setting, verification, or the data route dismisses pending transfer prompts and previews.
- Filter a large preview by action without loading every row into the app. Applying the review still covers the full approved selection.
- Show transfer phases, adjusted totals, and skipped paths and types. Inspect interrupted jobs by ID and confirm before releasing a recovery lock.
- Synchronization requires neither rsync nor SFTP. New jobs have no Undo or automatic preimage archive. Existing archives remain available. Keep a separate backup before replacing or removing items.

## 0.15.3 · December 20, 2026

- Large Whisk copies finish faster on deeply nested folders. PairSync checks for late changes in parallel before publishing the files and keeps the same Undo protections.

## 0.15.2 · December 20, 2026

- PairSync checks large Whisk copies faster by reading folder metadata in parallel on the receiving Mac. It checks the staged files against the transfer record before making them visible and keeps the same Undo protections.

## 0.15.1 · December 20, 2026

- Whisk collects metadata while copying new items. One native check prepares Undo and validates the staged files before they appear in the destination.
- Direct copies tolerate additions and removals inside a live source folder. Run Sync again to reconcile later changes.
- PairSync rechecks existing files before rsync writes and protects edits made while a mixed transfer finishes.

## 0.15.0 · December 20, 2026

- PairSync skips the extra content reread after ordinary transfers by default. Turn on **Verify contents after transfer** for a separate checksum comparison. Recovery backups and Undo still use checksums.
- Large comparisons process rows in batches. Repeat previews on compatible Macs can skip unchanged folders using both Macs’ filesystem event histories.
- Whisk records a compact Undo receipt for newly copied folders. Existing files keep rsync delta updates. Approved extra deletions run after transfers.
- Progress shows the current phase, item count, and rate, with a percentage and time estimate when totals are available.

## 0.14.1 · December 19, 2026

- Whisk copies can preserve hard links inside a folder without forcing PairSync to start over with rsync. PairSync verifies that all linked names stay inside the private copy.
- Show Log identifies the first affected path and Mac when a reviewed item changes, a new item appears at the destination, or a staged entry fails validation.
- PairSync includes Whisk 0.3.0. No separate Whisk update is needed for these fixes.

## 0.14.0 · December 19, 2026

- PairSync includes the Whisk 0.3.0 command-line helper. Enable **Use Whisk on Thunderbolt** in Sync settings to use it. A matching private helper on the other Mac leaves standalone Whisk untouched.
- Transfers skip named pipes, Unix sockets, character devices, and block devices. Open the skipped count or **Show Log** for each type and path. A skipped source item leaves its destination counterpart intact.

## 0.13.1 · December 19, 2026

- Directory transfers skip named pipes (FIFOs). Click the skipped count after a transfer to see the paths, or open **Show Log**.
- PairSync preserves symbolic links as written, including absolute links and links to missing targets.
- Fixed a stack overflow when checking large lists of files and kept the sender’s error details when a Whisk stream stops early.
- Install [Whisk 0.2.2](https://github.com/shreeve/whisk/releases/tag/v0.2.2) on both Macs for accelerated transfers of folders containing named pipes.

## 0.13.0 · December 17, 2026

- Moved **Copy** and **Sync** to the top of the window between the direction arrows. **To** marks the receiving Mac.
- Gave folder names more room. Hover over the transfer button to see the full destination path.
- Added **Check for Updates** to packaged development builds.
- For Thunderbolt transfers of files 8.589934592 GB or larger, use [Whisk 0.2.1](https://github.com/shreeve/whisk/releases/tag/v0.2.1) or later on the sending Mac.

## 0.12.2 · December 17, 2026

- Enabled Whisk for more large archives. The sync log explains when PairSync falls back to rsync.
- Added a single retry with `.local` when SSH can’t resolve a short hostname.
- Labeled each pane with its machine and folder so the labels stay put when direction changes.

## 0.12.1 · December 17, 2026

- Standardized compact sizes and speeds across PairSync, with exact byte counts on hover.
- Fixed missing progress details when rsync appends `B` to byte counts.

## 0.12.0 · December 17, 2026

- Combined transfers into one button. **Copy** handles new items, and **Sync** opens a review when names overlap.
- Added **Delete extra items** to the Sync preview, off by default. The lightweight Copy confirmation includes **Don’t ask again**.
- Added optional keyboard focus outlines that disappear on mouse input.

## 0.11.0 · December 17, 2026

- Added optional Whisk transfers over Thunderbolt. New files and folders can stream while rsync compares existing items.
- Added live progress showing the transfer engine, file count, current path, and speed.

## 0.10.1 · December 16, 2026

- Added automatic Thunderbolt routing after verifying the same Mac and SSH account.
- Put byte counts before filenames, limited display updates to twice a second, and remembered whether the log was open.

## 0.10.0 · December 16, 2026

- Added parallel SFTP for eligible new files of 268.435456 MB or more. Existing files use rsync for delta transfers.
- Sped up remote folder listings and used APFS clones for eligible local recovery copies.
- Added checks to prevent staged files from overwriting items created after review.

## 0.9.0 · December 16, 2026

- Redesigned the browser with equal panes, sortable columns, and three view sizes.
- Reduced flicker by keeping the current listing visible until the next folder loads.
- Added Option-click to skip routine reviews. Whole-folder transfers, deletions, and type replacements still require approval.

## 0.8.3 · December 16, 2026

- Clarified the two modes. **Mirror** deletes extra items within the selected folders, and **Update** keeps them.
- Sped up transfers by applying reviewed paths directly. Mirror limits deletions to reviewed names.

## 0.8.2 · December 16, 2026

- Added signed in-app updates through Sparkle and delayed restarts until PairSync is idle.
- Added Quick Look for local and remote files, range selection, and automatic deselection after verified transfers.
- Added transfer totals, live progress, and confirmation before syncing an entire folder with nothing selected.
- Enabled sparse copies by default for transfers, recovery, and Undo.

## 0.8.1 · December 15, 2026

- Shipped a signed, notarized app for Apple silicon Macs running macOS 27 or later, with Homebrew installation.
- Included sync previews, recovery copies, and **Undo Last Sync** in the public release.
- Improved keyboard navigation, accessibility, SSH error messages, and filtering in large previews.

## 0.8.0 · December 15, 2026 · Development build

- Added checksum-verified recovery copies before overwriting or deleting files.
- Added **Undo Last Sync** with a restore preview and checks for files changed since the sync.

## 0.7.0 · December 15, 2026 · Development build

- Added searchable previews that highlight deletions and type replacements.
- Guarded against overlapping folders and fixed remote paths containing wildcard characters.
- Fixed hangs in large remote folders and added a hidden-files toggle.

## 0.6.1 · December 23, 2025

- Added automatic detection of rsync 3 on remote hosts, including Homebrew installations.

## 0.6.0 · December 10, 2025

- Added SSH browsing in either pane, selection shortcuts, and right-click file actions.
- Added confirmation before syncing an entire folder or deleting an item.
- Fixed a bug that copied only the contents of a selected folder.

## 0.5.0 · December 9, 2025 · Development build

- Introduced a two-pane Mac app for syncing selected items or entire folders in either direction.
- Added SSH destinations, a live rsync log, and light and dark appearances.
