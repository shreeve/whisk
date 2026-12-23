# Whisk for Mac

Whisk shows two folders side by side, on your Mac or on another computer. Pick a direction, check what you want, and copy or sync it.

**Requires Apple silicon and macOS 27 or later.** [Install Whisk](../README.md#install), or [build it yourself](#build-from-source).

## Copy and sync

1. **Open the two folders.** Double-click folders, use the path at the top, or drop a folder on a pane. Click the folder’s name to jump to a folder above it or to another drive.
2. **Choose the direction** with **←** or **→** beside the center button. The receiving side says **To**.
3. **Check items.** Click one, **Shift-click** for a range, **⌘-click** for one more. Items dropped from Finder are checked for you. Checking a folder includes everything in it, also hidden items.
4. **Click the center button.**

| What you checked | The button says | What happens |
| --- | --- | --- |
| Only names that are new to the other side | **Copy** | Copying starts at once. Nothing is replaced. |
| Any name that is already there | **Sync…** | You see every change first. |
| Nothing | **Sync Folder…** | The same, for the whole folder. |

**Option-click** skips the preview if there is only something to add. For a whole folder it asks first. To look at the names before each copy, turn on **Settings → General → Confirm before copying new items**.

If a sync has nothing to do, Whisk says **Everything matches**.

## The preview

The list shows only what is different.

| | |
| --- | --- |
| **New** | Will be added |
| **Replace** | Will be replaced. The old file does not go to the Trash. |
| **Details** | Only the date, permissions, or tags change |
| **Extra** | Only at the destination, and stays |
| **Delete** | Only at the destination, and will be deleted |
| **Conflict** | Cannot be replaced safely, such as a file where the source has a folder |

Use the buttons above the list or **⌘F** to find something. The filter only changes what you see. **Sync** always applies the whole preview.

- **Delete extras** with the checkbox under the list. Whisk then counts everything inside the extra folders. If the number grows, it asks you to confirm. The **Delete Extras** setting in the main window starts every preview that way.
- **Conflicts** stop a sync until you fix them or choose **Skip Conflicts…**, which leaves those items alone.
- **An empty source** needs one more confirmation before anything is deleted.
- **The command at the bottom** does the same sync in Terminal. **Copy Command** copies it.

There is no undo. Keep a separate backup of anything you cannot lose.

## While it runs

The bar at the bottom shows what is done, the speed, and the time. **Cancel** or **Esc** stops. Finished files stay, and every name holds a complete file, old or new. To finish later, sync again.

Files can change while Whisk runs. It copies each one as it is at that moment. If something could not be copied, the result says so. Click the number to see the names and reasons.

**Log** shows every step, including the command that does the same.

## Settings that matter

- **Quick Mode** treats files of the same size and date as the same. It is on, because it makes repeat syncs very fast. Turn it off to compare contents as well.
- **Verify contents after transfer** reads every new file back and compares it. This takes longer.
- **Use Thunderbolt when available** sends files over the cable between two Macs.
- **Keep source items selected after a successful sync** leaves your checks in place.

## Use SSH

First make sure that you can log in without typing a password.

```sh
ssh -o BatchMode=yes user@host true
```

Then click **SSH** in either pane and enter the same name. It can be an alias from `~/.ssh/config`. If a short name does not work, Whisk also tries it with `.local`. **Disconnect** returns to your local folder. The other side must be on this Mac.

Whisk puts a small helper in `~/.local/lib/whisk` on the other computer. The app brings the one for Apple silicon Macs.

If something interrupts the connection, Whisk reconnects to the same folder when it can. It never switches connections during a transfer.

### Thunderbolt

Connect the cable, then connect with the other Mac’s usual name, such as `studio.local`. If the cable leads to the same Mac and account, Whisk uses it and shows **Thunderbolt** beside the name. If you plug in the cable later, disconnect and connect again.

If macOS stops the direct connection, Whisk uses SSH, which is slower, and says so in the log. To allow it, turn on Whisk in **System Settings → Privacy & Security → Local Network**, then reopen Whisk.

A custom port, proxy, or jump host in your SSH settings keeps its own route.

### If it does not connect

- **A `.local` name fails:** check the name in **System Settings → General → Sharing** on the other Mac. It can end in a number.
- **The host key is new:** connect once in Terminal and check the fingerprint. If it changed without a reason you know, stop and find out why.
- **Anything else:** **Details** shows what SSH said.

## Look at files

**Return** or a double-click opens a folder or shows a file in Quick Look. Files on another computer are downloaded for this and removed afterwards. Whisk asks before it downloads more than 25 MB.

Right-click an item to rename or remove it, or anywhere in a list to make a new folder. All of this works in both panes, on this Mac and on another computer. A new name never replaces another item.

**Move to Trash** works on this Mac. **Delete Permanently** on another computer cannot be undone. Both ask first.

If macOS does not let Whisk read a folder, choose it once with **Choose Folder…**.

## Shortcuts

| | Left, → | Right, ← |
| --- | --- | --- |
| Preview a sync | ⇧⌘S | ⌥⌘S |
| Focus the pane | ⌘1 | ⌘2 |
| Connect or disconnect SSH | ⇧⌘K | ⌥⌘K |
| Check all visible items | ⇧⌘A | ⌥⌘A |
| Uncheck all | ⇧⌘N | ⌥⌘N |

| In a list | |
| --- | --- |
| Move, or extend the range | ↑ ↓, or with ⇧ |
| Check or uncheck | Space |
| Check all | ⌘A |
| Open or show | Return |
| Quick Look | ⌘Y |
| Go up a folder | ⌘↑ |

| Anywhere | |
| --- | --- |
| Smaller or larger list | ⌘− or ⌘+ |
| Show hidden files | ⇧⌘. |
| Find in the preview | ⌘F |
| Cancel or close | Esc |

**Settings → General → Show keyboard focus** outlines the active control when you use the keyboard.

## Moving from PairSync

PairSync is now Whisk. When Whisk starts for the first time, it takes over PairSync’s settings. It does not change PairSync, so you can keep both for a while. macOS treats Whisk as a new app and asks again for access to folders and the local network.

PairSync and earlier versions of Whisk could leave unfinished jobs behind. Whisk 0.4 no longer works that way, and cannot continue them. If there are any, **Sync → Unfinished Jobs from Older Versions** lists them. **Show Files in Finder** opens the folder with their files, and **Remove from List** forgets the job without touching any file. To finish or clear such a job properly, open the version that started it. To simply get the files across, sync again.

## Build from source

You need an Apple silicon Mac with the macOS 27 SDK, stable Rust, and CMake.

```sh
macos/Scripts/build-app.sh
open dist/Whisk.app
```

Inside the app are three programs: the app itself, the `whisk` command, and the helper for other Macs. See [how it all works](engine.md) and [how to release it](releasing.md).
