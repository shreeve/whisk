<h1 align="center">
  <img src="Resources/icon.svg" width="80" alt=""><br>
  PairSync
</h1>

<p align="center">
  Sync two folders on your Mac or over SSH. Preview every change and undo the last successful sync.
</p>

<p align="center">
  <a href="https://shreeve.github.io/pairsync/">Website</a> ·
  <a href="https://github.com/shreeve/pairsync/releases/latest"><strong>Download for macOS</strong></a> ·
  <a href="#install-and-run">Homebrew</a> ·
  <a href="#shortcuts">Shortcuts</a> ·
  <a href="CHANGELOG.md">What's new</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/site/sync-dark.webp">
  <img src="docs/site/sync-light.webp" alt="Four items selected in Studio on the left, ready to preview a sync to Archive on the right.">
</picture>

## Install and run

**Apple silicon · macOS 27 or later · rsync 3**

[PairSync 0.15.3](https://github.com/shreeve/pairsync/releases/tag/v0.15.3) includes Whisk 0.3.0 for optional [Thunderbolt acceleration](#how-pairsync-chooses-a-transfer). The app and disk image are signed with Developer ID and notarized by Apple. PairSync updates its built-in helper. If you also use the standalone Whisk app, update it separately through **Whisk → Check for Updates…**.

### Homebrew

Homebrew installs PairSync and its rsync dependency together.

```sh
brew install --cask shreeve/tap/pairsync
```

Already using the cask? Quit PairSync, then run `brew update` followed by `brew upgrade --cask --greedy-auto-updates shreeve/tap/pairsync`.

### Direct download

1. Install rsync 3 with `brew install rsync` or `sudo port install rsync`. PairSync looks in `/opt/homebrew/bin` and `/opt/local/bin`. The remote Mac can use Apple's built-in rsync.
2. Download the DMG from [GitHub Releases](https://github.com/shreeve/pairsync/releases/latest). Each release includes a matching `.dmg.sha256` file and instructions for verifying the download.
3. Open the image, drag PairSync to Applications, eject the image, and open PairSync from Applications.

### In-app updates

Both installation methods support **PairSync → Check for Updates…**. PairSync checks GitHub daily through [Sparkle](https://sparkle-project.org/) and asks before installing. The updater verifies the signed feed and disk image and waits for any active sync, Undo, or open review to finish before restarting. Turn off automatic checks in **Settings → Updates** if you prefer to update manually. Keep rsync current separately.

## Adjust the browser

Choose **View → View Size** or **Settings → General → View size**. **Large** is the default. Use **⌘−** for a smaller view or **⌘+** for a larger one. Both panes change together and PairSync remembers the size. Row spacing is 24 points in **Small**, 29 in **Medium**, and 35 in **Large**. The number of visible rows depends on the window, transfer status, and log. Reviews and warnings stay full size.

When you open a folder, the previous list stays visible until the new one is ready. Its controls are inactive during the switch. For a slow connection, watch the status bar. If opening fails, choose **Retry** or **Back**.

## Choose what to copy

1. Open folders with a double-click, the breadcrumbs, or the folder picker. Both panes start at your home folder. When they show the same local folder, **Choose Destination…** opens the folder picker. Double-click a file to inspect it with **Quick Look**.
2. Click **←** or **→** beside the center button in the top toolbar. The arrows only set direction. Look for **To** beside the receiving machine. Hover over the center button for the full destination path.
3. Click to check or uncheck an item. **Shift-click** selects a range. **⌘-click** toggles another item and **⇧⌘-click** adds a separate range. **All** selects visible entries. A checked folder includes its hidden contents.
4. Click **Copy** for new items or **Sync** when any name already exists at the destination. The button changes automatically. With nothing checked, PairSync asks before using the entire folder, including hidden items. **Cancel** is the default.
5. After a successful sync, PairSync clears the source checks. To keep them, enable **Settings → Sync → Keep source items selected after a successful sync**. A cancelled or partial sync leaves them in place.

### Copy and Sync

| Selected names at the destination | Click | Option-click |
|---|---|---|
| All missing | **Copy** confirms the selected items | Copy without the confirmation |
| Any matching name | **Sync** previews all changes | Quick Sync keeps extras and skips routine review |

The Copy confirmation shows the selected names and available file sizes from the current listing. It opens without scanning inside folders. Check **Don’t ask again for new items** and confirm Copy to skip this step on future copies. To bring it back, enable **Settings → General → Confirm before copying new items**. Cancelling leaves the preference unchanged.

PairSync counts selected top-level items and checks names against the destination listing, including hidden entries. A Copy authorizes additions only. If an item appears at the destination, PairSync requires review or stops. Use the Sync menu or keyboard shortcuts for a full preview of any selection.

**Quick Sync can overwrite matching files, including newer ones.** Type replacements require approval. A selected file can replace a folder and its contents. Sync operations bypass the Trash. PairSync saves affected destination items first. Keep a separate backup of anything irreplaceable.

## Review the preview

Extra items are kept by default. When the preview finds extras, use the checkbox that names the count and destination, such as **Delete 2 extra items in Archive**. The rows change from **Keep** to **Delete** and the confirmation shows the deletion count. Toggling the checkbox reuses the same comparison. Each new review starts unchecked.

For example, selecting **Artwork** can offer to remove two extra files inside `Archive/Artwork`. The unselected `Drafts` folder in Archive stays untouched.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/site/delete-extras-dark.webp">
    <img src="docs/site/delete-extras-light.webp" width="730" alt="Sync preview from Studio to Archive with deletion of extra items enabled. Nine changes include deleting Rough sketch.png and Old logo.svg from Artwork.">
  </picture>
</p>

- **Transfer** shows the combined size of the files rsync expects to write, including those inside folders. The example has nine changes but only five files to write, totaling 6.5 MB. Deletions, unchanged files, metadata, and recovery copies are excluded.
- The list puts extras and type replacements first. **Update** changes an existing item, **Add** creates an entry, and **Metadata** changes attributes such as permissions or modification time. A folder may have both a metadata change and edits to its contents.
- Click the selection count to review the source names. Search and category filters only change the view. Confirming applies the entire preview.
- By default, rsync compares regular files by size and modification time. Enable **Settings → Sync → Compare file contents by checksum** when two different versions might have the same size and timestamp. This reads more data on both machines.
- Confirming skips a second full preview. PairSync saves recovery files, checks folder identities and metadata for affected entries, and limits the transfer to reviewed paths and their parent folders. Changes to those entries can require a fresh preview. Unlisted files stay out of the transfer, even when deleting extras.
- PairSync rejects overlapping folder trees on this Mac, including recognized SSH connections back to this Mac. Distinct hosts can still expose the same shared storage. Check those paths yourself.
- A preview is a snapshot. Avoid other writers during sync. Cancellation, permission errors, or a lost connection can leave partial changes and temporary files. Inspect **Show Log** and preview again. The live log retains up to 10,000 lines and reports omissions. Preview details are kept separately.

### What gets copied

| Source entry | Handling |
| --- | --- |
| Regular file or folder | Copy within the selected scope. |
| Symbolic link, including an absolute or broken link | Preserve the link text. Opening it later can lead outside the destination. |
| Named pipe (FIFO), Unix socket, character device, or block device | Skip and report the type and path. Keep any matching destination item and its contents. |

Click the skipped count in the preview or completion bar for details. If a quick operation has nothing to copy, check **Show Log**. PairSync uses rsync archive mode for ordinary copies and recovery. Sync and recovery can omit macOS ACLs, extended attributes, resource forks, and hard-link relationships.

### Comparison and verification

PairSync checks the transfer result, file counts, and metadata without a second full content read by default. Direct Whisk copies check staged folders in parallel against the transfer receipt before publication. Reviewed syncs check affected paths against the source. Recovery backups and Undo still use checksums.

Two **Settings → Sync** options control different reads.

- **Compare file contents by checksum** checks existing files during planning, even when size and modification time match. It forces a full comparison.
- **Verify contents after transfer** rereads the affected files on both sides to check the result. Enable it when you need an independent content check. With it off, a same-size edit with an unchanged timestamp can escape a metadata comparison.

On supported Macs a repeat preview can skip unchanged subfolders after a clean comparison. PairSync checks the change history on both sides. A gap in that history triggers a fresh comparison. This is a live filesystem, so pause other writers during a migration.

## How PairSync chooses a transfer

PairSync checks the selected names first. With Whisk enabled on a verified cable, Copy and Quick Sync stream eligible missing items together without a recursive dry run. For a mixed Quick Sync, rsync compares the other selected names in parallel. PairSync checks the private copy before publishing the new items and records what it needs for Undo. Whisk records metadata while writing. One independent metadata check on the receiving Mac also prepares Undo. The byte counter starts without a total because the stream discovers the files as it goes. The **Thunderbolt** label shows which connection is active. During a copy, the badge beside the progress bar identifies the engine moving data. The completed transfer and **Show Log** record which engines contributed.

A direct copy reads a live folder. A file added after Whisk lists its directory can wait until the next sync. A nested item that disappears before Whisk starts sending it can be omitted. Already copied items can remain even if the source later removes them. Run Sync again to compare. Destination extras stay in place unless you review and select **Delete extras**. A selected folder replacement or a change during a file read can still stop the copy.

- **Whisk** can send thousands of new files and folders in one encrypted stream. Enable both **Settings → Sync → Accelerate additions over SSH** and **Use Whisk on Thunderbolt**. The second option is off by default. Every packaged 0.15.3 build includes the [Whisk](https://github.com/shreeve/whisk) command-line helper. On compatible Macs, PairSync uses the verified SSH login to install a matching private copy under `~/.local/lib/pairsync/0.3.0/` on the peer. Direct selections use a private staging helper in a versioned subfolder. Updating PairSync updates its bundled helper. The standalone Whisk app and CLI remain independent.
- **SFTP** can use up to four channels for eligible new files of at least 256 MiB when Whisk is unavailable or disabled.
- **rsync** handles changes to existing files, so it can reuse matching blocks. It also handles local copies, reviewed deletions, Undo, and replacements. Turn off **Accelerate additions over SSH** to use rsync alone.

For a reviewed sync that keeps extras, PairSync batches additions when there are at least 2,000 new regular files with nonzero total size, a new folder with at least 64 MiB of total additions, or multiple new files of at least 256 MiB each. A single large addition can use Whisk independently. These are starting thresholds. See the [two-Mac benchmark](docs/whisk-benchmark.md) for measured times.

Acceleration requires rsync 3 and compatible system Ruby on both Macs, plus a destination on the same volume as private temporary storage. Reviewed batches also require a source that supports APFS clones into temporary storage. The direct path for missing items skips the source clone. Whisk can preserve multiple names for the same file inside a copied folder. PairSync checks that every hard link stays inside the staged batch. A link outside the batch or a sparse file detected during staging can send the job back to rsync. For a fully allocated large addition on a verified cable, Whisk takes priority even when an archive has a compressible header or padding. When choosing between parallel SFTP and rsync, PairSync favors rsync compression only if all three samples compress well. **Show Log** explains why a transfer used a fallback. When a staged entry fails validation or a reviewed item changes, the log identifies the first affected path and machine when available. Hover over a shortened line to read its full text.

For reviewed changes, PairSync rechecks the affected paths before writing to the destination. Each staged item requires a free name. Some staging errors allow a retry with rsync after cleanup and revalidation. A failed checksum stops the operation. Once publication begins, an error stops the sync. Check the log for partial changes. Direct Copy verifies the private staging copy before publication. Reviewed syncs verify the affected files after transfer. A successful sync produces one Undo record. After an interruption, the next eligible accelerated sync with the same Mac can clean up leftover staging files.

## Follow a transfer

The status bar shows elapsed time. Comparison and finalization show item counts and rates as records arrive. A progress bar shows the fraction complete when the total is known. A first scan counts items as it discovers them. During staging you can see the average rate. The byte count appears before the filename. Both refresh up to twice a second during a transfer. The counter combines staged files with progress from supported rsync clients. Compression and reuse of existing data can reduce actual network traffic. Saving recovery files and verifying changes can take time even after the copy reaches 100%.

PairSync remembers whether you left the log open or closed. It records file changes either way and keeps up to 10,000 recent lines. Scroll up in **Show Log** to pause following. Scroll back to the bottom or turn on **Follow output** to resume. Hover over a shortened line for the full path.

**Settings → Sync → Use sparse files** is on by default. PairSync uses [rsync’s `-S` (`--sparse`) option](https://www.samba.org/ftp/rsync/rsync.1.html) for copies, recovery files, and restores. On supported filesystems such as [APFS](https://developer.apple.com/documentation/foundation/about-apple-file-system), long runs of zeros can occupy much less disk space than the displayed file size. The file reads back identically. Keep free space for future writes. Turn this option off for files that deliberately reserve disk space with zeros. Changing it won’t rewrite unchanged files.

For databases and virtual machines, shut down the writer or copy a consistent snapshot or backup. Sparse copying changes how bytes are stored. It cannot coordinate with an active writer.

## Undo a sync

Choose **Sync → Undo Last Sync…** or click **Undo Last Sync…** in the status bar. Review the original destination and the proposed restore, then click **Undo Sync**. PairSync restores displaced files and removes the additions from that sync. It leaves unrelated paths alone. The review also works after restarting the app or navigating elsewhere. If the original destination was remote, connect either pane to the same SSH name first.

Before a sync or undo, PairSync saves the previous versions in a dated folder under `~/Library/Application Support/PairSync/Recovery/`. **The copies live on this Mac**, including copies from remote destinations. Allow space for the affected files and time to transfer and verify them. A failed backup stops the sync. Use a narrower selection if the sync would include the recovery folder itself.

With sparse files enabled, PairSync can speed up backups of large files at the top level of a local destination. When the recovery folder is on the same APFS volume, PairSync can clone those files into the archive. Each copy stays independent as the original changes. PairSync still verifies the saved contents by checksum.

Only the most recent successful sync has automatic undo. PairSync checks for later edits, recreated files, changed access permissions, and moved folders. It stops if it cannot verify that restoration is safe. Cancelled and partial transfers can leave some changes in place.

For an older sync, a partial transfer, or a conflict, choose **Sync → Show Recovery Files**. Open the dated folder and inspect `Before`. Copy the versions you need to a separate folder for comparison. `Recovery.json` lists the original destination and affected paths. Files added by the sync have no previous version. Dated copies remain until you remove them in Finder. Removing the latest copy prevents automatic undo.

The recovery feature covers syncs. A separate context-menu **Delete Permanently** on an SSH host still deletes the item immediately after confirmation.

## Use SSH

In Terminal, verify that you trust the host key and can log in without an interactive prompt. Test the same SSH name you plan to enter in PairSync.

```sh
ssh -o BatchMode=yes user@host true
```

Click **SSH**, enter `user@host` or a `~/.ssh/config` alias, then press Return. If SSH cannot resolve a short name such as `alex@studio`, PairSync tries `alex@studio.local` once. Login failures, host key warnings, and connection timeouts stop the attempt. Use an alias for a custom port or jump host. PairSync uses your keys and SSH configuration. It has no password prompt. **Disconnect** restores the previous local folder.

**Prefer Thunderbolt when available** is on by default. Plug in the cable before connecting, then enter the other Mac’s name (for example, `studio.local`). PairSync first logs in normally. If both Macs have active Thunderbolt Bridges on the same IPv4 network, it verifies a direct SSH route to the same Mac and account. A **Thunderbolt** label beside the host shows when PairSync selected that route. Browsing, transfers, and Undo share the choice. Reconnect after attaching the cable. If the SSH pane says **This Mac**, disconnect that pane and use a local folder there.

If the check fails, PairSync keeps the original connection. Enter a literal IP address or clear the checkbox in the SSH dialog to use your chosen route. Custom ports, jump hosts, proxies and explicit SSH interface bindings keep their configured routes. To switch after plugging or unplugging the cable, disconnect and reconnect. If a transfer was interrupted, check the destination and preview again.

If a name ending in `.local` fails, check the other Mac’s local hostname under **System Settings → General → Sharing**. A hostname can have a numeric suffix. For an unfamiliar host, confirm its fingerprint with the owner before trusting it. If the identity has changed, stop and investigate. **Details** shows the original message from SSH.

The remote needs rsync and a POSIX shell with `stat` and `xargs -0`. PairSync looks for Homebrew or MacPorts rsync 3 first, then uses rsync on the remote PATH. Direct remote-to-remote copies are unsupported.

On Macs with a compatible system Ruby, PairSync uses it over SSH to list folders and check groups of files faster. No extra installation is needed. Other hosts use the standard rsync listing and `stat` checks. All hosts use rsync for planning, changed files, and checksum verification.

Right-click a file and choose **Quick Look**, or double-click it. Previewing leaves its checkmark alone. Local files open in place. SSH previews use a temporary copy that PairSync removes when you close the preview. Files over 25 MB require your approval before downloading. Quick Look supports regular files and skips symbolic links.

Right-click an item to select or remove it. **Move to Trash** applies to individual local items. **Delete Permanently** on an SSH connection removes the remote item and its contents. Each requires confirmation.

## Shortcuts

| Action | Left → right | Right → left |
| --- | --- | --- |
| Preview Sync | ⇧⌘S | ⌥⌘S |

| Browsing | Left pane | Right pane |
| --- | --- | --- |
| Focus pane | ⌘1 | ⌘2 |
| Connect or disconnect SSH | ⇧⌘K | ⌥⌘K |
| Select all visible items | ⇧⌘A | ⌥⌘A |
| Deselect all | ⇧⌘N | ⌥⌘N |

Turn on **Settings → General → Show keyboard focus** for a subtle outline when navigating with the keyboard. Using the mouse hides it. The setting is off by default and does not change shortcuts or selection.

Use **↑** and **↓** to move, **Space** to toggle a checkmark and **⌘A** to select all visible items in the focused pane. Use **⇧↑** and **⇧↓** to extend or shrink a range. Hold **⌘** with Shift to keep earlier groups. **Home** and **End** jump to the first and last items.

**Return** opens a folder or previews a file. **⌘Y** opens Quick Look. **⌘↑** goes up a folder. Each file list takes one Tab stop. With VoiceOver, use the default action to toggle selection or choose **Quick Look** or **Open folder**.

Use **⇧⌘.** to toggle hidden files, **⌘,** for Settings, **⌘F** to focus the filter in a preview and **⌥⌘Z** to review Undo Last Sync. **Esc** dismisses a preview or cancels an active transfer. A dismissed preview returns focus to its preview or undo button.

## Build from source

Use an Apple silicon Mac with Swift 6, the macOS 27 SDK, current stable Rust with Cargo, and CMake. SwiftPM downloads the pinned Sparkle framework. Packaging compiles the matching [Whisk source](https://github.com/shreeve/whisk) with locked dependencies. PairSync 0.15.3 uses [Whisk b47332b](https://github.com/shreeve/whisk/tree/b47332b584e72560bd86836cf1bd6cf601cc9cdf) for the staging receipt extension. The tagged 0.3.0 source alone lacks that extension. The script checks version 0.3.0, protocol `WHISK-8`, and the private staging protocol.

Use the matching checkout at `../whisk` or set `WHISK_SOURCE` to its absolute path. To build with a separate checkout of the pinned source, run the following from the PairSync repository.

```sh
export WHISK_SOURCE="$PWD/../whisk-pairsync-0.15.3"
git clone https://github.com/shreeve/whisk.git "$WHISK_SOURCE"
git -C "$WHISK_SOURCE" switch --detach b47332b584e72560bd86836cf1bd6cf601cc9cdf
cargo build --release --locked --bin whisk --manifest-path "$WHISK_SOURCE/Cargo.toml" --target-dir "$WHISK_SOURCE/target"
"$WHISK_SOURCE/target/release/whisk" --whisk-stage-protocol  # pairsync/0.3.0/stage-v4
```

Build and open the development app in the same shell.

```sh
./Scripts/build-app.sh
open dist/PairSync.app
```

The development app includes the bundled CLI and **PairSync → Check for Updates…**. A bare `swift run PairSync` omits the packaged helper and updater. See [LAUNCH.md](LAUNCH.md) for disk images, signing and release checks.

## Test

```sh
swift test                     # Local tests without SSH or a hardware peer
./Scripts/test-remote.sh        # Local tests plus private loopback SSH
./Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors
```

The Swift suite runs without a Whisk checkout. Seven physical Thunderbolt checks require a separate [two-Mac run](HANDOFF.md#two-mac-whisk-check). The loopback script uses private temporary keys and a random port on 127.0.0.1. It needs no changes to Remote Login or your SSH configuration. See [HANDOFF.md](HANDOFF.md) for the architecture, the packaged-window test, and checks on a second Mac.

[Changelog](CHANGELOG.md) · MIT license
