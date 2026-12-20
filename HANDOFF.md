# Maintainer guide

Read [AGENTS.md](AGENTS.md) for working rules, [README.md](README.md) for user-facing behavior, and [LAUNCH.md](LAUNCH.md) for packaging. Run commands from the repository root. The [Swift 6 package](Package.swift) targets macOS 27 and pins Sparkle 2.11.0. SwiftPM downloads it on first build.

## Pick up the work

| State | PairSync | Whisk |
| --- | --- | --- |
| [Published release](https://github.com/shreeve/pairsync/releases/tag/v0.15.3) | 0.15.3, build 24 | Bundled CLI, 0.3.0, `WHISK-8` with `stage-v4` |
| Development source | 0.15.3-dev, build 24d1 | Whisk 0.3.0 source with the private `stage-v4` extension |

1. Check `git status -sb` and `git log -1 --decorate`. Compare [Info.plist](Resources/Info.plist) with the [changelog](CHANGELOG.md). A commit can include unreleased work. The public update channels follow the latest GitHub release and cask.
2. Start with [the local suite](#run-the-checks). Use [the source setup](README.md#build-from-source) for packaging or hardware tests. Use [Whisk b47332b](https://github.com/shreeve/whisk/tree/b47332b584e72560bd86836cf1bd6cf601cc9cdf) for the private `stage-v4` protocol. A separate Whisk app installation cannot satisfy the build script.
3. On December 20, 2026, the 0.15.3 development source passed 177 local and loopback tests and eight physical Thunderbolt cases, including Undo. See the [indexed checks](docs/whisk-benchmark.md#indexed-checks-on-nested-folders) on disposable synthetic trees. See the benchmark notes for timing boundaries and the comparison of both helpers’ fingerprints. Repeat affected checks after changes.
4. Before a release, get owner approval, date the changelog section, reconcile the version-specific README and [website](website/README.md) text, and follow [release verification](LAUNCH.md#prepare-a-release). Development builds have no notarization ticket.

## Find the relevant code

| Task | Start in `Sources/` | Tests in `Tests/` |
| --- | --- | --- |
| Direction, Copy prompt, review, and shortcuts | `SyncControls.swift`, `Sync.swift`, `Confirmations.swift`, `PreviewSheet.swift`, `PairSyncApp.swift` | WorkspaceTests, ViewTests |
| Navigation, selection, focus, and redraws | `FileBrowserViewModel.swift`, `FileList.swift`, `KeyboardFocus.swift`, `LogPanel.swift` | ListingTests, ViewTests, RemoteTests |
| Scope, skips, verification, and Undo | `SyncPlan.swift`, `SyncPreview.swift`, `PathSafety.swift`, `FileVersion.swift`, `Recovery.swift` | PreviewTests, SyncPlanTests (`SyncTests.swift`), RecoveryTests |
| SSH and routing | `Remote.swift`, `Thunderbolt.swift`, `Command.swift` | RemoteTests, ThunderboltTests, PeerTests, CommandTests |
| Comparison and progress | `ComparisonRows.swift`, `ComparisonIndex.swift`, `SpellingIndex.swift`, `ScanProgress.swift` | PlannerTests, BenchmarkTests |
| Acceleration and progress | `QuickCopy.swift`, `ParallelTransfer.swift`, `WhiskTransfer.swift`, `WhiskTree.swift`, `SFTP.swift`, `TransferBar.swift` | QuickCopyTests, WhiskPeerTests, WhiskDirectoryTests, RemoteTests |

`AppUpdates` starts once per workspace when an app bundle provides a feed. Sparkle manages the user's check schedule. The workspace lock gates manual and scheduled checks. If the user accepts an already offered update during a transfer, Sparkle's relaunch waits for the workspace to unlock. `WorkspaceTests` covers this during sync, Undo, and overlapping sheets.

## Follow a transfer

1. `FileBrowserViewModel` owns each pane’s pending endpoint and last complete listing. Navigation invalidates the revision and blocks actions immediately. The displayed path, rows, and checks remain together until a new listing is ready. Only the current request may show progress after 150 ms, commit a listing, or publish an error. Back reads the previous location again. See the [browser design notes](docs/design/IMPLEMENTATION.md).
2. `Workspace` in `Sync.swift` coordinates both panes, commands, and the live log on the main actor. For Copy or Quick Sync with Whisk enabled, start with [the direct path](#transfer-paths). The following planning steps describe the standard review path. The Copy prompt uses selected rows from the current listing. Only confirming it can save the opt-out. Copy and Option-click retain the same checks for late arrivals. With no source selection, a `FolderPrompt` binds the whole-folder choice to the current endpoints, intent, and settings. Each review stores both pane revisions and an immutable `SyncPlan`. Only the current review can be applied. Quick sync can proceed directly from planning to recovery only when there are changes and none is a deletion or type replacement. Clear source checks only after verification succeeds on the chosen transfer path, subject to the saved preference.
3. `SyncPlan` builds the rsync command for a whole folder or a nonempty selection. The initial comparison of selected roots uses `-r --no-relative --from0 --files-from`. Reviewed selections with no removals in Update mode use a nonrecursive relative list of exact paths with modern rsync. Mirror keeps its anchored filters, deletion cap and `--delete-after`. Each item starts with `./` to preserve names starting with a hash or semicolon. Selections never become separate process arguments.
4. `PathSafety.swift` compares directory identities and both physical and browsed ancestors. For selections, check the actual landing paths. An existing symlink may itself be replaced. Do not assume path spelling, case folding alone, or the absence of `--delete` makes a transfer safe.
5. `SyncPreview.swift` parses itemized changes and confirms whether a new object would replace a different type. `keepingExtras()` derives the default choice from one comparison. It drops optional deletion paths and their ordered stamps while retaining all deletions necessary for type replacements. Only the approved path set enters recovery and transfer. Repeated `--itemize-changes` during preview includes unchanged rows for detecting case collisions. A remote volume with unknown case rules is treated conservatively. Only regular file contents contribute to the logical transfer size. `RsyncProgress` parses the local client’s aggregate byte count. `Sync.swift` combines this with staged bytes because rsync’s own percentage can include unchanged entries.
6. `RecoveryStore.prepare` takes a private directory lock, saves displaced files and verifies the snapshot. `PreparedSync.verifiedCommand` checks folder identities and `FileVersion` stamps for the affected paths and parents. It reuses the preview’s `RecoveryPaths` to limit the transfer without a second full dry run. The internal mirror plan also caps deletions at the reviewed count. External edits to an approved path can still race with rsync.
7. Choose the [transfer path](#transfer-paths) according to intent, scope, and engine eligibility. A successful reviewed run goes through `PreparedSync.finish()`. Direct Copy has its own verification and completion sequence.
8. `Command.swift` owns process launch, separate stdout and stderr drains, streaming, and cancellation. Blocking reads run outside Swift's cooperative pool. Stdin uses an unlinked temporary file. When selections need both a root list and nested filters, rsync opens the private root list by name. The command removes that list on exit, cancellation, or launch failure. Cancellation gives the rsync client one second to coordinate cleanup before signalling its remaining process group. Other commands receive group termination immediately. Escalation follows after three seconds in either case. The destination refreshes after a transfer, including partial or cancelled runs.

## Comparing large trees

`ComparisonRows` consumes rsync stdout in batches. It retains changes, skipped paths and a bounded directory summary. Case and Unicode checks use an in-memory dictionary for the first 32,768 keys and temporary SQLite for more. Memory still scales with the number of changes in a full review. Direct Whisk copies of missing folders avoid expanding that list.

`ComparisonIndex` saves a clean full comparison of at least 1,024 entries in a private `.comparison-*` file under the recovery root. Keys include endpoints, direction of flow, scope and mode. Treat the record as disposable. It expires after one hour. Its cursors precede enumeration. Both startup-volume identities, boot sessions and FSEvents histories must match. The helper rejects missing or incomplete history, hard-link events, journal drops, root changes and mount events. It tracks up to 4,096 directories in the top three levels and emits up to 128 disjoint exclusions for a dry run only. Any destructive result from a pruned pass requires an unpruned comparison. Checksum comparison, Undo and post-transfer validation bypass the index. This optimization depends on event delivery and does not provide a filesystem snapshot.

`ScanMeter` sends updates roughly twice a second. A discovery pass has no total. A known count includes all entries being checked, including directories. Transfer totals count regular files and their logical bytes separately. See [large-tree measurements](docs/whisk-benchmark.md#large-tree-planning-and-completion) for workloads and limitations.

## Transfer paths

- **Copy and Quick Sync.** With both acceleration settings on, `QuickCopy.run` can stage selected missing files and directories with Whisk before a recursive comparison. For a mixed Quick Sync, rsync compares the remaining names concurrently. A destructive change requires review. Whisk records metadata as it writes. The direct path requests `--stage-receipt` and requires the private `stage-v4` peer. Before the first exclusive move, Whisk checks staged metadata against the receipt. The receiver saves an authenticated directory schedule as a private sibling of the batch. On macOS, up to eight readers can check different depths concurrently. The checker still reads fresh metadata for every entry. It refuses a changed schedule, altered metadata or a directory replaced by a link. Cleanup removes the schedule, including on cancellation. One consumer restores byte-sorted traversal order for both the staging and Undo digests. PairSync checks selected names, skipped scope, counts, physical payload and, with deep verification, logical size. It records root stamps immediately after each move and checks them against the finished job. Revalidate mixed rsync targets again immediately before writing. With `verifyContents` on, `QuickCopy.verify` also compares staged contents by checksum and checks each skipped path. `QuickCopy.run` checks source root identity, permissions, individual selected file versions and destination vacancy before publication. It finishes any remaining rsync work, fingerprints the destination, and calls `RecoveryStore.complete`.
- **Reviewed transfer.** `PreparedSync.runTransfer` can accelerate additions when keeping extras with no destructive changes. `TransferQueues` separates whole trees from individual candidates. `WhiskTree.candidates` groups eligible additions for a private source clone and a single stream. Individual large files can use Whisk or parallel SFTP. `SFTP.swift` assigns disjoint 64 KiB ranges with up to 32 outstanding per channel. Only staged additions leave the rsync manifest. Their parents remain for metadata. Existing files retain rsync delta matching. Undo, deletions, and type replacements use rsync.
- **Staging and fallback.** Preserve source identities, the private same-volume stage (`/private/tmp/pairsync-stage-<UUID>`), its journal under the recovery lock, and exclusive publication. Pin the parent before Whisk creates the file and check the sealed identity before publishing. A pre-publication error may permit cleanup and revalidation for rsync. Never retry after publication begins. Staging progress alone proves neither verification nor delivery. Check **Show Log** for fallback, cancellation, or verification errors before retrying.
- **Hard links and diagnostics.** `WhiskTree.swift` counts links by device and inode and rejects aliases outside the private batch. Each name contributes to the metadata digest, and optional content verification checks every name. Whisk sends each shared payload once. Preserve the original names in errors for numbered staging roots. `FileVersions.requireMatch` uses the ordered paths from the same stamp comparison to identify the first changed item.
- **Helper contract.** The [build script](Scripts/build-app.sh) compiles the locked CLI, verifies its arm64 slice, version, and protocol, and signs `Contents/MacOS/whisk`. `WhiskTransfer.available` checks the bundled executable’s protocol and the verified Thunderbolt SSH control socket. The CLI can install its peer at `~/.local/lib/pairsync/0.3.0/whisk` independently of standalone Whisk. Direct selections use its isolated sibling `stage-v4/whisk`. Require a direct route, a valid completion event, and successful process exit. Keep the Swift JSON parser and the staging receipt implementation in Whisk’s `src/stage.rs` in sync.
- **File types.** Preserve symlink text without dereferencing links. `SyncPreview.swift` parses rsync special entries and device warnings, then checks their source types independently. FIFOs, sockets, character devices, and block devices become typed `SkippedItem` records. Exclude matching destination paths and proposed child deletions from the approved changes. Recovery uses the archived manifest and bypasses source skip filtering. Use `PreviewTests`, `RemoteTests.testSpecialFilesAreReportedInBothDirections`, and `WorkspaceTests.testCompletionListsSkippedItemsWithoutOpeningLog` for regressions.

## Endpoints and browsing

`Remote.swift` keeps SSH options with the host. It recognizes connections back to this Mac using the current boot session. The remote rsync server starts in a literal, quoted directory and receives only `./` as the transfer path. This avoids wildcard expansion and newline loss. The server verifies the folder identity after changing directories. Local endpoints are checked immediately before process launch. The SSH control directory is short enough for Unix socket paths, private to the user and checked before reuse.

`Thunderbolt.swift` checks both Macs’ active hardware ports after an ordinary authenticated login. It uses the configured host key name, a fresh control socket, strict key checking, and the local bridge address. Both route lookups, socket addresses, boot session, login, and home folder must agree. Only the selected `SSH.options` change. Keep the original host name in rsync paths, user-facing labels, and Undo records. Never retry a write on another route.

On Darwin, the SSH login probes the system Ruby interpreter with an empty environment and gems disabled. When available, one read-only program lists a directory using NUL-separated names and integer timestamps. Another streams literal names from stdin for batches of at least 32 version checks. The version records must match Darwin `stat` byte for byte, including the unsigned device number, octal mode, and nanosecond times. Changing this format can invalidate existing Undo receipts. Other hosts use the original rsync listing and `stat` checks. Failed or incomplete reads stop the operation. A refresh always reads the directory again.

The `sparseFiles` preference defaults to true. `SyncPlan` captures it for the preview, sync, recovery capture, and verification. Undo uses the setting at the time of its own review. `-S` changes physical allocation for written files. It does not change the logical size or force a copy of an unchanged file.

`FilePreview.swift` uses the local URL for regular files. For SSH it checks the remote folder and file, caps the receiver at the listed size and fetches one literal name into a private directory. `FilePreviewSheet` presents Quick Look and removes the copy on close. Large SSH previews require consent before any download.

Context-menu removal is separate from sync. `Deletion.swift` binds the dialog to one endpoint, item, and pane revision. Remote deletion checks both the directory and item inside the command that removes the item. Local deletion uses the Trash.

## Recovery invariants

The controlling Mac stores recovery data under `~/Library/Application Support/PairSync/Recovery/`. Keep the dated archives and `.stage-*` journals intact during diagnosis. The [recovery guide](README.md#undo-a-sync) covers manual restoration.

- With sparse handling enabled, `seedArchive` tries to clone reviewed top-level regular files of at least 8 MiB from a local destination into the private archive on the same volume. It pins both directories and the file by descriptor and verifies their identities. No folder is cloned. A clone is an independent file. Never use hard links here. The normal rsync checksum copy and separate verification run even when cloning succeeds.
- Each capture creates a private dated directory with `Before/` and `Recovery.json`. A partial capture is discarded. A verified capture survives a later failure. Tests inject an isolated store. Never use personal folders for test transfers.
- Reviewed `RecoveryPaths` includes every affected relative path and its parents. Direct Whisk copies store only the new roots and a `CopiedTrees` digest of the descendants. Undo expands those names only after checking the receipt and requires the same digest. Older records have no compact field. Capture excludes additions. The post-transfer stamp excludes deletions. NUL-delimited, anchored include rules and a final exclusion protect unlisted siblings, even under `--delete`. The dry run rejects unexpected entries.
- A lock on the recovery directory serializes writers across app instances. The existing `Latest.json` is unlinked just before the first possible destination write. Only a successful transfer with completed final checks publishes a new receipt. An undo saves its own manual recovery copy and consumes the previous receipt.
- Undo requires the dated record to match the latest receipt, verifies saved and destination file stamps and checks the sets of additions and deletions. It uses a currently connected SSH host with the recorded name and checks the original folder identity. The receipt contains no login credentials or SSH options.
- A selection leaves unrelated root siblings alone. Track the root's owner, group, and mode even when its timestamp can change. For an explicit root metadata change, track the full stamp. File version hashes detect changed metadata and identities. The workspace passes `verifyContents` (default false) to the direct and reviewed paths. The low-level reviewed finish API defaults to strict verification for callers without a setting. Recovery archives and Undo always use content checks. The independent `checksum` setting controls the initial comparison.

## Run the checks

Choose the check that fits the change. The release-mode loopback run is the standard transfer check. Use the [shared Mac wrapper](AGENTS.md#development-checks) where available.

```sh
swift build -Xswiftc -warnings-as-errors
swift test
./Scripts/test-remote.sh
./Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors
./Scripts/test-remote.sh --enable-code-coverage
```

- `swift test` skips SSH-dependent cases unless a test host is supplied. Install local rsync 3 for real transfers. Run as a normal user so permission checks are meaningful.
- `test-remote.sh` starts a private sshd on loopback with ephemeral host and client keys, a pinned known-hosts file, and an isolated starting directory. It forwards options such as `--filter RemoteTests` to SwiftPM. It shuts down the fixture on exit.
- `ViewTests` mounts SwiftUI views in an offscreen AppKit window. These tests exercise native controls and bindings. Use a logged-in Mac for the full suite.
- `PeerTests` supports testing against another Mac. Use the command below with a trusted SSH name. It creates its own UUID-named folder under `/tmp`, exercises transfers with and without deleting extras over SSH, verifies the returned bytes and undoes both directions. It checks permission changes, disconnected hosts, and unrelated additions before removing its fixture. If the test process is forcibly killed, a scratch directory may remain.

```sh
PAIRSYNC_TEST_PEER=your-ssh-alias swift test --filter PeerTests.testRoundTrip
# With the cable attached, require verified automatic selection.
PAIRSYNC_TEST_THUNDERBOLT=1 PAIRSYNC_TEST_PEER=your-mac.local swift test --filter PeerTests.testRoundTrip
```

## Test the packaged window

Quit other copies of PairSync. Run these from a logged-in Mac with Accessibility permission for the terminal. The script opens one new instance and sends events to that process only. Keep the window active. The default app is `dist/PairSync.app`. An optional final argument selects another built bundle.

```sh
./Scripts/test-window.swift
./Scripts/test-window.swift --large
PAIRSYNC_TEST_PEER=your-ssh-alias ./Scripts/test-window.swift
```

The script sets a temporary home for the launched app, verifies the displayed endpoints and checks that undo reads from the isolated recovery folder. It exercises the SSH editor, appearance and view size, Copy confirmation, Quick Look, range selection, whole-folder confirmation in both directions, preview totals, filtering, focus restoration, Delete extras layout stability, quick sync, and Undo. It compares the files after cancellation, sync and restoration. The small run also checks the update command and automatic-check preference.

The optional peer run requires a trusted host with noninteractive SSH login. It creates a private `000-PairSync-<UUID>` folder in the remote login directory, opens it through the accessibility action and uses it as a read-only source for the sync. The script removes its two files and the folder on exit. All destinations and recovery files stay local. Run the 10,000-file case separately.

The large run reports elapsed time and resident memory sampled at each checkpoint. Timings include accessibility polling and reflect the current machine. To investigate stalls, attach Instruments’ Time Profiler to the displayed PairSync process during the run and inspect the main thread and Hangs track. Exercise the log past its history limit. `LogPanel` wraps an AppKit table so an update formats only visible rows. Test clearing and following the log when changing this code.

## Before releasing

Use throwaway data. Include an unrelated destination sibling, a hidden item inside a selected folder, a file replacing a directory, and a pair of equal-length files with matching timestamps but different bytes.

- Check buttons and shortcuts in both directions. Click the current direction twice. Confirm that a pending SSH login blocks transfers and Disconnect returns to the previous local folder.
- Toggle Delete extras in a preview and check that only optional removals change. Review hidden changes, filter by action, cancel and check the original bytes. Edit a reviewed item and confirm that a fresh preview is required.
- Apply the file-versus-directory case. Verify the scope, refresh, and live log. Try checksum comparison and cancel a large copy. A cancellation cannot roll back completed work. Inspect the destination for partial changes or a temporary file.
- Try same-folder, parent, child, symlink, and case-alias paths on both case-sensitive and case-insensitive volumes. Check that distinct, safe sibling copies still work.
- Check keyboard focus, hidden-only folders, Trash and permanent-delete prompts, Light, Dark, and System appearance. Verify the packaged app and DMG using the release guide.

## Two-Mac Whisk check

Use a trusted second Apple silicon Mac with noninteractive SSH, an active Thunderbolt Bridge, rsync 3, and compatible system Ruby. Build [the packaged app](README.md#build-from-source) first. The tests create disposable folders and may leave the private versioned helper installed on the peer. Run from a session with access to the physical network. Use the peer’s SSH name so automatic route verification runs.

```sh
PAIRSYNC_TEST_PEER=other-mac.local \
PAIRSYNC_TEST_WHISK="$PWD/dist/PairSync.app/Contents/MacOS/whisk" \
swift test -c release --filter 'QuickCopyTests|WhiskDirectoryTests|WhiskPeerTests'
```

Check for actual passes of all four `QuickCopyTests` cases, `WhiskDirectoryTests.testNewTree`, `WhiskPeerTests.testArchiveOverThunderbolt`, and `WhiskPeerTests.testWhiskAndSFTP`. Missing environment variables skip hardware cases. The standard fixtures include 2,048 files and a 256 MiB archive. See the [benchmark instructions](docs/whisk-benchmark.md#reproduce) before opting into larger runs.
