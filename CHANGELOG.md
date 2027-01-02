# Whisk changelog

Dates use Mountain Time.

## 0.5.1 · January 1, 2027

Install the same version on every computer.

### Added

- The app shows the percentage beside the progress bar, such as 47.2%.

### Fixed

- **Neither Mac goes to sleep during a job.** Whisk now runs `caffeinate` on both, from the comparison until the job is over. Before, only the Mac you started the app on stayed awake. The other one could sleep after a minute and drop the connection, and with the `whisk` command either could. The screen can still turn off, and closing the lid still puts a Mac to sleep.
- If the connection is lost, Whisk says so. Before, it could say “failed to fill whole buffer” and name a folder that had nothing wrong with it.

## 0.5.0 · December 30, 2026

Installing and updating Whisk now work the same way as in the author’s other Mac apps. Copying and syncing have not changed. Install the same version on every computer.

### Added

- **A one-command installer.** `curl -fsSL https://raw.githubusercontent.com/shreeve/whisk/main/install.sh | bash` installs the app and links the `whisk` command. End it with `| bash -s -- --uninstall` to remove both.

### Changed

- Whisk comes as a disk image, `Whisk.dmg`: open it and drag Whisk to Applications. The installer, Homebrew, and in-app updates use the same file.
- Updates are signed with a key of Whisk’s own, no longer one it shared with another app.

## 0.4.3 · December 29, 2026

Install the same version on every computer.

### Fixed

- **Syncing to Desktop, Documents, or Downloads no longer leaves items out as “could not copy”.** macOS notes on each file and folder which apps may open it, in a tag for that Mac alone (`com.apple.macl`). Whisk tried to copy that tag, and gave up on the item if macOS had added to it. In folders this also left today’s date and tighter permissions behind, and kept all extra items in place. Sync again to correct such folders.
- Whisk no longer replaces that note on the other Mac.

### Changed

- If tags or access rules cannot be copied, the reason now says so.

## 0.4.2 · December 22, 2026

Whisk now leaves more alone when something is not as expected. Install the same version on every computer.

### Fixed

- **A file that gets shorter while it is copied from or to another computer no longer replaces the old copy.** Before, the new copy could lack its last part, and Whisk reported success, even with `--verify`. Now the old copy stays, and the file is listed. The same rule holds on one computer.
- **An edit at the destination after the preview is noticed even if it keeps the size and date.** The file stays, and is listed. Only files with several names (hard links) are still judged by size and date.
- A folder that appears at the destination after the preview keeps its permissions and contents, and is listed.
- Files whose contents are only in iCloud now count as left out in a preview too. Before, Whisk could say that everything was up to date.
- Two files that are separate at the source, but share one file in the copy, get separate files again.
- If a disk reports that it could not store everything at the end, Whisk reports it too.
- `whisk` with thousands of names from one folder starts at once.

### Changed

- **Extra items stay if something else could not be copied.** An extra can be the only copy of a file that moved to a folder Whisk cannot read. Fix or exclude what is listed, then sync again.

## 0.4.1 · December 22, 2026

### Fixed

- **A folder that Whisk cannot read is always named.** If nothing else was different, 0.4.0 left it out of the list, said that everything was up to date, and exited with 0. The command now lists it and exits with 2, and the app shows a warning.
- The computer with the source refuses questions about items that the job leaves out. Before, it could answer with a checksum.

### Changed

- The preview lists what it leaves out. Click the number of skipped items at the top to see names and reasons.
- **Use Thunderbolt when available** in Settings is the only Thunderbolt setting. It covers the login and the files. The separate checkbox in the SSH window is gone.
- Whisk treats every hidden folder like any other. Only the names that you exclude are left out.

### Removed

- The import of settings from older apps, and the list of unfinished jobs from before 0.4.
- The unused shortcuts ⇧⌘F and ⌥⌘F. ⇧⌘S and ⌥⌘S preview a sync.

## 0.4.0 · December 22, 2026

The app and the `whisk` command share a new engine. The app needs macOS 27. On macOS 13 to 26, stay with 0.3.0.

### New

- **The Mac app shows two folders side by side.** Copy, sync, and delete extras in either direction, on this Mac, over SSH, or over a Thunderbolt cable.
- **`whisk sync` makes one folder match another.** It adds and replaces, and deletes only with `--delete`. Use `-n` for a preview.
- **The app shows the matching command** in the preview and the log. **Sync → Copy Command** copies it.
- **Copy starts at once,** without a preview or stages. On one APFS volume it clones, which takes almost no time or space.
- **Files may change while Whisk runs.** It copies each as it is, moves on, and lists what it could not copy. After a stop, sync again.
- **Tidy up as you go.** Right-click to make a new folder or rename an item, in either pane. A menu on each folder’s name leads to your other drives.
- **A quick repeat.** Files of the same size and date count as unchanged. Whisk is several times faster than `rsync` for most work. See the [benchmarks](docs/benchmarks.md).
- **A new icon.**

### Changed for the command

- Copying into a folder no longer needs a slash: `whisk photos backup` makes `backup/photos` if `backup` is a folder. `backup/` makes the folder if it is missing.
- A name that is already taken is left alone and listed, and the rest is copied. Before, the whole copy stopped.
- `--ssh` replaces `WHISK_TRANSPORT`. `--files-from0` is gone. Name the items, or use `whisk sync --only`.
- Whisk exits with 2 if it had to leave something out.
- `--json` has new events. The [README](README.md#in-scripts) lists them.
- The helper on the other computer is now in `~/.local/lib/whisk`. A `whisk` that you installed there yourself is no longer replaced.

### Changed for the app

- A stopped job leaves nothing behind to recover.
- Quick Mode works on every disk. Dates are compared as finely as both disks can store them, and permissions are ignored on disks that have none, such as exFAT.
- Hard links are kept as links in a sync. They are no longer conflicts.
- If something changed at the destination after the preview, Whisk leaves it alone and lists it.
- Neither `rsync` nor SFTP is needed on either side.

## 0.3.0 · December 19, 2026

- Whisk preserves symbolic links verbatim, including directly selected, absolute, and dangling links. Opening a copied link can lead outside the destination. The CLI and app drop the `--unsafe-links` opt-in.
- Named pipes, Unix sockets, and character and block devices are skipped and reported by type and path. The CLI emits JSON `skipped` events and the Mac app shows a clickable skip count.
- Both ends require `WHISK-8`. The Mac app uses a separate, versioned remote helper. The command keeps using `~/.local/bin/whisk`.

## 0.2.2 · December 19, 2026

- Directory copies skip named pipes (FIFOs) without opening them or interrupting the transfer.
- Whisk refreshes private 0.2.0 and 0.2.1 helpers on matching systems. Update Whisk on both Macs if you use Homebrew or manage the helper yourself.

## 0.2.1 · December 17, 2026

- Fixed an archive header error that caused transfers of files 8.589934592 GB or larger to fail.
- Increased the Thunderbolt receive buffer to keep transfers moving during brief disk stalls.
- Added automatic updates for private 0.2.0 helpers on matching systems. For Homebrew-managed helpers, update Whisk on both Macs.
- Added **Check for Updates** to preview builds and signed the Sparkle update feed.

## 0.2.0 · December 17, 2026

- Added multi-item copies to the command line. Whisk sends files and folders together in one stream.
- Added automatic Thunderbolt detection when connecting by SSH name. Whisk checks the cable route on both Macs.
- Added drag-and-drop copying, destination review, and live transfer speeds to the Mac app.
- Added `--json` progress reports so other programs can show the active file, file count, and bytes transferred.

## 0.1.0 · December 16, 2026

- Introduced the `whisk` command for local and SSH copies. Whisk stages each copy and refuses to overwrite existing items.
- Added direct TLS 1.3 transfers over link-local connections such as Thunderbolt Bridge.
- Added `--exclude` to skip items by name. Whisk skips unsafe symbolic links by default.
- Shipped a signed, notarized Mac app with the bundled command, Homebrew installation, and Sparkle updates.
