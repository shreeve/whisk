<h1 align="center">
  <img src="Resources/icon.svg" width="80" alt=""><br>
  PairSync
</h1>

<p align="center">
  Sync two folders on your Mac or over SSH. Review changes before replacing or deleting files.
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

**Apple silicon · macOS 27 or later**

The [development build](#build-from-source) includes the Whisk library and SSH helper. The instructions below describe that build. For the signed and notarized [PairSync 0.15.3 release](https://github.com/shreeve/pairsync/releases/tag/v0.15.3), see its [installation requirements and guide](https://github.com/shreeve/pairsync/blob/v0.15.3/README.md#install-and-run).

### Homebrew

Homebrew installs the published release and its dependencies.

```sh
brew install --cask shreeve/tap/pairsync
```

Already using the cask? Quit PairSync, then run `brew update` followed by `brew upgrade --cask --greedy-auto-updates shreeve/tap/pairsync`.

### Direct download

1. Download the DMG from [GitHub Releases](https://github.com/shreeve/pairsync/releases/latest). Follow the installation requirements for that release and verify the download using the matching `.dmg.sha256` file.
2. Open the image, drag PairSync to Applications, eject the image, and open PairSync from Applications.

### In-app updates

Both installation methods support **PairSync → Check for Updates…**. PairSync checks GitHub daily through [Sparkle](https://sparkle-project.org/) and asks before installing. The updater verifies the signed feed and disk image and waits for any active sync or open review to finish before restarting. Turn off automatic checks in **Settings → Updates** if you prefer to update manually.

## Adjust the browser

Choose **View → View Size** or **Settings → General → View size**. **Large** is the default. Use **⌘−** for a smaller view or **⌘+** for a larger one. Both panes change together and PairSync remembers the size. Row spacing is 24 points in **Small**, 29 in **Medium**, and 35 in **Large**. The number of visible rows depends on the window, transfer status, and log. Reviews and warnings stay full size.

When you open a folder, the previous list stays visible and inactive until the new one is ready. If opening fails, PairSync refreshes the previous folder and restores checks for items still there. If macOS denies access, use **Choose Folder…** to select the folder in the system picker. **Show Log** gives the exact error.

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
| Any matching name | **Sync** previews all changes | Apply additions immediately; review changes to existing items |

The Copy confirmation shows the selected names and available file sizes from the current listing. It opens without scanning inside folders. Check **Don’t ask again for new items** and confirm Copy to skip this step on future copies. To bring it back, enable **Settings → General → Confirm before copying new items**. Cancelling leaves the preference unchanged.

PairSync counts selected top-level items and checks names against the destination listing, including hidden entries. A Copy authorizes additions only. If an item appears at the destination, PairSync requires review or stops. Use the Sync menu or keyboard shortcuts for a full preview of any selection.

For one new folder with owner write permission, **Copy** checks the folder name and starts moving files into private storage while Whisk scans the rest. **Copying while scanning** shows bytes processed and a growing item count. Once the scan finishes, **Checking the copy** shows the totals. The progress bar stays indeterminate while Whisk checks the files and places the folder in the destination in one step, including any hard links within it. A late conflict stops publication. For a point-in-time copy, stop writers first.

If you select up to 128 new writable folders without hard links, each folder can appear in one step. An interruption can leave some folders delivered and others staged. Names outside the selection stay behind. Other selections can appear one entry at a time.

During Update or Mirror, selecting matching regular files alongside those folders still lets each folder appear in one step. The matching files stay untouched.

During copying, the rate beside the byte count shows how much file data Whisk processes per second, including APFS clones. **Placing items in destination** means Whisk is moving prepared items into their final locations on the receiving volume. This step shows items per second. Both rates use the last two seconds of progress. Wait for **Copy completed** or **Sync completed** before ejecting a drive. The copied item count includes folders and links.

With nothing selected, confirm the whole folder first. Option-click can start additions immediately. Changes to existing items still require review.

## Review the preview

Check the **From** and **To** paths. The preview lists additions, replacements, metadata changes, deletions, and paths Whisk will leave alone. Use the action buttons or **⌘F** to filter the paths. **Previous** and **Next** move through pages of up to 256 rows. Sync applies the entire reviewed plan across all pages and filters.

- **Quick Mode** starts on. Matching sizes and precise modification times can skip content comparison. This can miss edits with restored timestamps. Turn it off to compare contents. **Settings → Sync → Verify contents after transfer** controls an independent check of copied data.
- **Delete Extras** starts off. Turn it on to mirror within the selected scope, including hidden children. Unselected siblings remain outside the scope. Changing either option closes the preview and requires a fresh comparison.
- **Occupied items** require confirmation that nobody else will write to either tree during the sync. Confirm the exact deletion count separately. An empty source requires an additional confirmation before removing destination contents. Deletions bypass the Trash. Keep a separate backup.
- **Update Details** appears when a complete preview contains only changes to details such as dates or permissions. Choosing it confirms that nobody else will write to either folder during the update. File contents stay intact.
- **Conflicts**, including a file opposite a directory, block the original preview. Resolve them or choose **Skip Conflicts & Review…** when independent changes remain. Whisk compares again and protects conflicting paths, their children, and affected hard links. Check the reduced preview, confirm the omissions, and review any remaining deletions separately. Skipped conflicts appear in the result. Whisk preserves symlink text, including dangling targets. It skips special files such as sockets and named pipes and protects the corresponding destination paths.

## How PairSync chooses a transfer

The development build uses the Whisk Rust library for local transfers and for transfers with one SSH endpoint. It uses the authenticated SSH connection for control and can install a matching private helper under `~/.local/lib/pairsync/` on the peer. The packaged helper targets Apple silicon Macs. A different platform needs a matching peer build. New profiles enable **Settings → Sync → Use a verified Thunderbolt data connection**. PairSync remembers your choice and uses the direct route only after verifying the bridge.

### First large transfer

1. Choose an empty destination folder on a volume with room for the entire copy and its metadata. Leave **Delete Extras** off. Stop apps that write to the source if you need a consistent snapshot.
2. Enable **Settings → Sync → Verify contents after transfer**. This adds independent reads and takes extra time. Select the source items, check the arrow and destination, and choose **Copy**.
3. Keep the originals. Check the completion message and any skipped items in **Show Log**. For a second comparison, turn **Quick Mode** off and preview the same selection. Review any differences before approving another transfer.

## Follow a transfer

**Show Log** displays the job ID, destination recovery location, and outcome. Receipts report published items, logical bytes, and the full skipped count. PairSync warns when a source item changed or disappeared and keeps the selection for review. The live log shows the last 256 skipped paths and how many earlier entries it omitted. Click the skipped count to page through all recorded paths and types.

**Esc** requests cancellation. **Stopping…** can last several seconds when Whisk needs to check and remove thousands of private files. **Destination unchanged** means the job stopped before publication and left no private job to inspect. Otherwise a stopped transfer can leave published files. Inspect the destination before starting a fresh preview. PairSync keeps unresolved jobs available for inspection and never retries a failed write on another route.

If the receiver runs out of space, check **Show Log**. When PairSync reports **Destination unchanged**, free space on the receiving volume and start a fresh copy with the preserved selection. If it says **Check the destination**, inspect the job first. Leave private recovery files in place.

If the app or peer stops during a folder scan, inspection can show the folder as **Uncertain**. Its inventory and total size are incomplete. Keep its private folder intact. This inspection is read-only.

If a reply is lost, PairSync checks the receipt without repeating the transfer. Only a verified completion clears the outstanding job after a lost reply. The timer includes preparing the selection, comparing, transferring, and refreshing the destination. It pauses while you review or confirm.

Whisk needs private recovery storage on the destination volume outside both trees. On the receiver’s home volume, local jobs and SSH downloads use `~/Library/Application Support/PairSync/Recovery`. SSH uploads use `~/.pairsync-recovery` on the receiving host. On a separate volume, the receiver uses `.pairsync-recovery-<uid>` at the volume root. Choose a destination folder inside that volume and make sure your account can create the private directory. **Show Log** gives the exact location. **Sync → Show Recovery Files** opens local storage, including existing dated archives.

### Review an interrupted transfer

1. Choose **Sync → Inspect Last Job** or select an earlier attempt under **Sync → Inspect Unresolved Job**. For an upload, reconnect to the receiving account first. Downloads can be inspected offline. If the job is missing from this Mac’s history, open the original destination folder, point the transfer arrow toward it, and choose **Sync → Inspect Job by ID…**. Enter the pending job’s 32 hexadecimal digits from the receiver message or original log.
2. Check the job ID, destination, recovery folder, and affected paths. Compare the expected item with the destination and private copies. The private byte count shows logical sizes. Shared storage, compression, and sparse files affect actual disk usage.
3. A pending job blocks subsequent writes using that recovery folder. If all entries are accounted for, confirm **Acknowledge Interruption**. If some are uncertain, check the files carefully. When available, **Archive and Release Lock** preserves the evidence and allows a fresh preview. Cancel leaves the lock in place. If the evidence changes, inspect again. Unresolved directory delete protection requires repair before release.

Both actions preserve all private files and visible changes. The job stays incomplete. PairSync won’t resume or undo it. Start a fresh preview for further changes. For an eligible completed job, **Delete Receipt** permanently removes the two logs after confirmation. You lose the ability to inspect that receipt. This operation leaves your destination files and interrupted jobs alone.

If a message identifies `.stage-` entries, leave them in place and check their origin and contents in the receiver’s recovery folder. They block new transfers there and cannot be cleared with a Whisk job ID.

## Use SSH

In Terminal, verify that you trust the host key and can log in without an interactive prompt. Test the same SSH name you plan to enter in PairSync.

```sh
ssh -o BatchMode=yes user@host true
```

Click **SSH**, enter `user@host` or a `~/.ssh/config` alias, then press Return. If SSH cannot resolve a short name such as `alex@studio`, PairSync tries `alex@studio.local` once. Login failures, host key warnings, and connection timeouts stop the attempt. Use an alias for a custom port or jump host. PairSync uses your keys and SSH configuration. It has no password prompt. **Disconnect** restores the previous local folder.

**Prefer Thunderbolt when available** is on by default. Plug in the cable before connecting, then enter the other Mac’s name (for example, `studio.local`). PairSync first logs in normally. If both Macs have active Thunderbolt Bridges on the same IPv4 network, it verifies a direct SSH route to the same Mac and account. A **Thunderbolt** label beside the host shows when PairSync selected that route. Browsing and transfers share the verified route. Reconnect after attaching the cable. If the SSH pane says **This Mac**, disconnect that pane and use a local folder there.

If the check fails, PairSync keeps the original connection. Enter a literal IP address or clear the checkbox in the SSH dialog to use your chosen route. Custom ports, jump hosts, proxies, and explicit SSH interface bindings keep their configured routes. To switch after plugging or unplugging the cable, disconnect and reconnect. If a transfer was interrupted, check the destination and preview again.

If browsing works but the Thunderbolt data connection reports **No route to host**, check the cable and **System Settings → Privacy & Security → Local Network** on the Mac running PairSync. To send the data through SSH, turn off **Settings → Sync → Use a verified Thunderbolt data connection** and start a fresh preview. PairSync never replays a transfer automatically.

If a name ending in `.local` fails, check the other Mac’s local hostname under **System Settings → General → Sharing**. A hostname can have a numeric suffix. For an unfamiliar host, confirm its fingerprint with the owner before trusting it. If the identity has changed, stop and investigate. **Details** shows the original message from SSH.

Use a POSIX shell and an SSH account that permits multiplexing. Reconnect if the pinned master expires. Whisk handles remote folder listings and Quick Look downloads over the authenticated connection. Direct remote-to-remote copies are unsupported.

Right-click a file and choose **Quick Look**, or double-click it. Previewing leaves its checkmark alone. Local files open in place. SSH previews use a temporary copy that PairSync removes when you close the preview. Files over 25 MB require your approval before downloading. Quick Look supports regular files and skips symbolic links. In both panes, select a symbolic link to copy the link itself. To browse a linked folder, open its actual location.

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

Use **⇧⌘.** to toggle hidden files, **⌘,** for Settings, and **⌘F** to focus the preview filter. **Esc** dismisses a preview or cancels an active transfer. Dismissing a preview returns focus to its opener.

## Build from source

Use an Apple silicon Mac with Swift 6, the macOS 27 SDK, stable Rust with Cargo, and CMake. SwiftPM downloads the pinned Sparkle framework. Use a matching Whisk 0.4.0 source checkout at `../whisk`, or set `WHISK_SOURCE` to its absolute path. The checkout must provide `include/whisk.h`, the native sync API, and the private SSH engine.

The app and loopback scripts run `Scripts/build-whisk.sh` to build the locked library and helper together and check the helper’s protocol against the library. Before using SwiftPM directly, run:

```sh
bash Scripts/build-whisk.sh
```

Build and open the development app in the same shell.

```sh
./Scripts/build-app.sh
open dist/PairSync.app
```

The development app includes the private `whisk-engine` peer as `Contents/MacOS/whisk` and **PairSync → Check for Updates…**. A bare `swift run PairSync` omits the packaged helper and updater. See [LAUNCH.md](LAUNCH.md) for disk images, signing, and release checks.

## Test

```sh
swift test                     # Local tests without SSH or a hardware peer
./Scripts/test-remote.sh        # Local tests plus private loopback SSH
./Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors
```

The Swift suite links Whisk. Physical Thunderbolt checks require a separate [two-Mac run](HANDOFF.md#two-mac-whisk-check). The loopback script uses private temporary keys and a random port on 127.0.0.1. It needs no changes to Remote Login or your SSH configuration. See [HANDOFF.md](HANDOFF.md) for the architecture, the packaged-window test, and checks on a second Mac.

[Changelog](CHANGELOG.md) · MIT license
