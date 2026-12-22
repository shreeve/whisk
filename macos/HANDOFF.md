# Mac app maintainer guide

Read [AGENTS.md](../AGENTS.md) for working rules, the [app guide](../docs/app.md) for user-facing behavior, and the [release guide](../docs/releasing.md) for packaging. **Run the commands below from `macos/`.** The [Swift 6 package](Package.swift) targets macOS 27 and pins Sparkle 2.11.0. It links the Rust library from the parent directory. The version comes from `Cargo.toml`.

The app was PairSync until Whisk 0.4.0. Its commits are part of this repository’s history. `git log --follow` crosses the move into `macos/`. These names hold existing user data or identify deployed helpers, so keep them: `Application Support/PairSync/Recovery`, `.pairsync-recovery`, `.pairsync-recovery-<uid>`, `~/.local/lib/pairsync`, and the `pairsync/<version>/engine-<n>` protocol. The test environment variables also keep their `PAIRSYNC_` prefix.

`Sources/PairSyncImport.swift` copies an explicit list of settings and the unresolved job locators once, then sets `importedPairSync`. It runs only under the release bundle identifier so test bundles never read real settings.

## Find the relevant code

| Task | Start in `Sources/` | Tests in `Tests/` |
| --- | --- | --- |
| Window, shortcuts, preferences, and updates | `WhiskApp.swift`, `PairSyncImport.swift`, `ContentView.swift`, `SettingsSheet.swift`, `Theme.swift` | WorkspaceTests, ViewTests, PairSyncImportTests |
| Navigation, selection, and connections | `Browser.swift`, `FileBrowserPane.swift`, `FileList.swift`, `Remote.swift` | ListingTests, RemoteTests, ThunderboltTests |
| Local listings, archive placement, Quick Look, and context-menu deletion | `Files.swift`, `FileActions.swift` | RecoveryTests, VolumeTests, WhiskBrowseTests, RemoteTests |
| Review, consent, progress, and job history | `Workspace.swift`, `WhiskReviewSheet.swift`, `TransferBar.swift` | WorkspaceTests, ViewTests, ProgressTests |
| Whisk requests, remote browsing, execution, and receipts | `WhiskJob.swift` | WhiskJobTests, WhiskPeerTests, WhiskBrowseTests |

`WhiskJob.swift` is the only Swift source that imports `CWhisk`. Whisk owns recursive discovery, comparison, planning, writes, verification, and journal reconciliation. The app lists the current local folder for display, manages SSH login, collects consent, and presents engine results. The browser’s name index only chooses a button label and prompt.

## Follow a transfer

Without **Verify contents after transfer**, `WhiskReview.onePass` is true: `whisk_copy` or `whisk_execute` finishes the work in one pass, and the workspace keeps no recovery locator. The rest of this section covers verified transfers.

For one selected Copy item, the workspace requests `copyTree` from engine-15. Whisk chooses streaming only after an exact parent join proves a new writable folder. Save the recovery locator before `execute` as for any approved job. A streaming summary describes only the root. Show processed bytes and a growing count without a percentage during `Streaming`. A full preview keeps the ordinary review. Test this path with `ProgressTests`, `WhiskJobTests`, and the local, separate-volume, SSH, and Thunderbolt directory round trips.

Sample progress immediately. During streaming execution, check for the first bytes at 25 ms intervals for up to five intervals. After the first bytes or the fifth interval, sample every 125 ms. A short transfer can finish discovery between ordinary samples. `testStreamingFolderProgressThroughDestinationRefresh` requires a live byte count before completion and independently checks all 2,048 files.

1. `WorkspaceSheet` binds one operation sheet at a time to a unique ID. Dismissing a stale sheet cannot cancel its successor. The workspace checks both pane revisions and the selected scope. Comparison, verification, data route, and deletion options invalidate pending transfer prompts and reviews. Whole-folder transfers require confirmation. Copy authorizes additions only. The optional Copy confirmation starts off and changes only on approval. Copy calls `whisk_copy` without a review unless **Verify contents after transfer** is on. Sparkle waits for the workspace lock before restarting the app.
2. `WhiskRequest` passes literal paths, selection, options, and revisions through `CWhisk` to `src/ffi.rs`. `WhiskJob` retains the opaque handle on a serial worker queue. Cancellation can overlap a blocking call. Whisk owns the review, its spill storage, and the single-use approval. `whisk_action_page` seeks within one action. Offsets count matching rows before Swift applies localized path search. Approval covers every action across the immutable review. Never derive write instructions from displayed strings.
3. Keep Quick Mode independent of post-transfer verification. Changes to comparison or deletion settings invalidate review. Require the reviewed action for occupied mutations, a separate confirmation of the reviewed deletion count, and separate empty-source consent. A conflict blocks execution. Skipping conflicts consumes the blocked review and requires a matching fresh comparison, reduced preview, and explicit consent to the omissions.
4. In `Remote.swift`, `SSHMaster` resolves the authenticated socket, checks owner and identity, and obtains the numeric server address from that connection. `ThunderboltRoute` verifies a direct route before it is eligible for payloads. Control stays on SSH. A lost master requires reconnection. Compare the exact private protocol from the Rust library with the bundled helper before opening a remote job.
5. The receiver owns private storage, the recovery lock, and the journal. `RecoveryStore.forDestination` selects local storage. `WhiskJob.prepareUploadStorage` asks the approved receiver to prepare `~/.pairsync-recovery` on its home volume or `.pairsync-recovery-<uid>` at a separate volume’s root. Save the path, approved ID, and destination before execution. `lookupStorage` resolves the peer location without creating it. Use the inspected receipt’s `pending` flag. Inspect on a lost acknowledgment. Never replay. Preserve selections on failure, refresh the destination after an execution attempt, and keep dated archives accessible in Finder.
6. `lastWhiskJob` and `outstandingWhiskJobs` store job locations only. **Inspect Last Job** and **Inspect Unresolved Job** inspect on a fresh handle. The sheet pages the path evidence, private storage, and totals. Ordinary acknowledgment requires zero uncertain entries. Archiving uncertain entries requires its own confirmation. Rust binds each action to the inspected evidence, SSH socket identity, and paths on that handle. The receiver reconciles again under lock and archives all private slots intact. Only a verified completed receipt with no pending job is eligible for explicit disposal. A failed or lost acknowledgment requires fresh inspection. Neither automatic inspection nor dismissal releases the interlock.
7. `Scripts/build-whisk.sh` compares the C header with the bytes embedded in the Cargo library build. Inspect `WhiskRevision`, `WhiskHeaderSHA256`, and `WhiskEngineProtocol` in the packaged Info.plist. The monotonic transfer timer includes selection, plan construction, comparisons, approval, execution, and the matching listing refresh. The status timer resumes with accumulated machine time after each prompt or review.

After a lost execution reply `WhiskJob.checkReceipt` requests only the reconciled outcome and skipped paths. The handle cannot authorize a recovery action. An explicit inspection requests the detailed report and binds consent to that evidence. If `.stage-` entries block a new job, preserve them and investigate their origin separately. Whisk cannot inspect them by job ID.

An interrupted streaming reservation has an unknown source total. `WhiskReceipt.publicationSummary` shows only confirmed publication counts and bytes for incomplete, uncertain receipts with zero planned bytes. Use the same summary in the sheet and log. The private storage count comes from detailed inspection. It cannot authorize acknowledgment, archival, or disposal. `RecoveryManagementTests` checks the unknown total and a pending job with known totals.

**Inspect Job by ID…** binds a manually entered ID to the destination pane and its revision. Use this for a pending journal on a fresh profile. Completion retires only the matching locator: aliases and recovery paths can be reused across receivers. A confirmed `unpublished` execution failure retires just that attempt and restores the previous last job. Keep the locator if the reply is lost, cleanup is uncertain, or inspection finds no receipt. The bridge returns the full skipped count, a flag for any missing or changed source, and the last 256 skipped entries. Use `WhiskJob.skippedPage` on the same handle to read every path and type. Rust retains the full evidence for acknowledgment.

`Tests/NativeReview.swift` exercises the production Whisk comparison, approval, execution, and inspection APIs on disposable trees. Remote folder listings and Quick Look use the private Whisk helper. Context-menu deletion is independent and checks the approved endpoint, item, and revision.

## Run the checks

Choose the check that fits the change. The release-mode loopback run is the standard transfer check. Use the [shared Mac wrapper](../AGENTS.md#mac-app-checks) where available.

```sh
bash Scripts/build-whisk.sh
swift build -Xswiftc -warnings-as-errors
swift test
./Scripts/test-remote.sh
./Scripts/test-remote.sh -c release -Xswiftc -warnings-as-errors
PAIRSYNC_WORKSPACE_PROFILE=1 ./Scripts/test-remote.sh -c release --filter WhiskJobTests.testWorkspaceProgressThroughDestinationRefresh
./Scripts/test-volume.sh
./Scripts/test-remote.sh --enable-code-coverage
```

- `swift test` skips SSH-dependent cases unless a test host is supplied. Run as a normal user so permission checks are meaningful.
- `test-remote.sh` starts a private sshd on loopback with ephemeral host and client keys, a pinned known-hosts file, and an isolated starting directory. It forwards options such as `--filter RemoteTests` to SwiftPM. No SFTP subsystem is configured. The harness fails if either endpoint invokes `rsync` or `sftp` through its test `PATH`. The SSH boundary test compares every byte in both directions one byte below and above 268.435456 MB. The script shuts down the fixture on exit.
- Use `PAIRSYNC_WORKSPACE_PROFILE=1 ./Scripts/test-remote.sh -c release --filter RemoteTests.testStreamingDisconnect` to measure the app's return and private cleanup separately. Cancel on the first page and after 2,048 private files, in both directions. A disconnected sender cannot infer a clean stop from the local test's view of the remote filesystem.
- `test-volume.sh` mounts a disposable APFS image for local and SSH receiver tests. It checks publication, inspection, and a 540 MB upload that fills the image as a single file, with a queued sibling, and inside a streaming folder. Check the receiver's diagnostic, selection, previous receipt, private cleanup, and live SSH master. Use a separate, expendable drive for hardware timings.
- `ViewTests` mounts SwiftUI views in an offscreen AppKit window. These tests exercise native controls and bindings. Use a logged-in Mac for the full suite.

- `PeerTests` uses a trusted SSH name and the packaged helper. It creates a UUID-named folder under `/private/tmp`, exercises both deletion settings, checks sparse allocation and returned bytes, and inspects receiver receipts. If the test process is forcibly killed, a scratch directory may remain.

```sh
export PAIRSYNC_TEST_WHISK="$PWD/../dist/Whisk.app/Contents/MacOS/whisk-engine"
PAIRSYNC_TEST_PEER=your-ssh-alias swift test --filter PeerTests.testRoundTrip
```

### Directory round trips

[DirectoryRoundTripTests.swift](Tests/DirectoryRoundTripTests.swift) runs the same 140-entry selection in both directions. Each leg checks Copy, a clean full comparison, Update with a same-size edit and restored timestamp, and Mirror with one reviewed deletion. It inspects each receipt and independently checks the receiver’s SHA-256 inventory, permissions, short sparse gaps by allocation, extended attribute, protected directory, literal symlink, empty directory, and excluded siblings. A hard-linked pair spans two directories. Another file has an unselected source alias and must converge after Copy and Update. Each source includes nested setgid directories with mode `02775`, a compressed file, and a tracked document with Hidden and No Dump set. The separate-volume workspace test also compares exact hole boundaries.

| Route | Test | Fixture |
| --- | --- | --- |
| Local folders | `testLocalDirectoryRoundTrip` | Two temporary folders and a fresh return folder |
| Separate volume | `testSeparateVolumeDirectoryRoundTrip` | `./Scripts/test-volume.sh` mounts a disposable APFS image |
| Physical external drive | `testPhysicalExternalDirectoryRoundTrip` | Explicit `PAIRSYNC_TEST_EXTERNAL_VOLUME` mount point on a dedicated expendable APFS drive |
| SSH | `testSSHDirectoryRoundTrip` | Private loopback sshd or a trusted Mac, with Thunderbolt preference disabled |
| Thunderbolt | `testThunderboltDirectoryRoundTrip` | Trusted Mac with a verified bridge and a matching pinned SSH address. The bridge’s transmitted and received byte counters must each cover the dense payload on the corresponding leg. |

Run `./Scripts/test-remote.sh -c release --filter DirectoryRoundTrip` for local and loopback coverage. After building the app, run both physical routes with `PAIRSYNC_TEST_WHISK="$PWD/../dist/Whisk.app/Contents/MacOS/whisk-engine" PAIRSYNC_TEST_PEER=your-ssh-alias swift test -c release --filter 'PeerTests.test(SSH|Thunderbolt)DirectoryRoundTrip'`. The physical drive test creates a private UUID directory on the specified mount and keeps its recovery store inside that directory. Use only a dedicated test drive. An image run does not establish physical drive coverage.

Record the controlling Mac separately from the transfer direction. A successful push and pull exercise the same initiator for the direct socket. To test both initiators, run the suite from both Macs. An SSH session over the bridge can succeed even when the controller cannot open its separate TLS socket. Check the scoped route and Local Network access in the same launch environment. Keep direct-route failures separate from any explicit SSH rerun.

PairSync development build 25d1 with the engine-13 worker and directory reader fixes passed all 11 physical tests from each controller. The signed helper `e766333d…` matched the bundle and both installations. The first Mac passed 203 Swift release tests with 13 environment skips, separate-volume image tests, and the packaging and signature checks. The workspace observed the first progress event at 10.96 ms and bytes at 71.01 ms in one loopback run. Measure visible frames separately.

## Test the packaged window

Quit other copies of Whisk. Run these from an unlocked Mac with Accessibility permission for the terminal. The script opens one new instance and sends events to that process only. Keep the window active. The default app is `../dist/Whisk.app`. An optional final argument selects another built bundle.

```sh
./Scripts/test-window.swift
./Scripts/test-window.swift --large
./Scripts/test-window.swift --stream
PAIRSYNC_TEST_PEER=your-ssh-alias ./Scripts/test-window.swift
```

The script verifies the original signature, copies the bundle to a temporary folder, assigns a unique bundle identifier, signs that copy locally, and verifies its signature and launch identity. A temporary home isolates files; a separate preferences domain protects settings and saved job locations. Never run these interactions with the installed app’s identifier. The test checks the displayed endpoints, Whisk receipt, and file contents. It covers prompts, cancellation, both directions, review invalidation, filtering, deletion approval, focus restoration, Copy, and Quick Sync. Test the distribution signature separately.

`--stream` selects a single new folder containing 10,000 disposable files. It checks the Copy confirmation, “Copying while scanning” label, count without a percentage, completed receipt, refreshed listing, and selection. It checks every copied file and the existing destination siblings. Timings start at confirmation and include Accessibility polling. They measure when the controls are observable through Accessibility, which can differ from the first rendered frame.

The optional peer run requires a trusted host with noninteractive SSH login. It creates a private `000-Whisk-<UUID>` folder in the remote login directory, opens it through the accessibility action and uses it as a read-only source for the sync. The script removes its two files and the folder on exit. All destinations and recovery files stay local. Run the 10,000-file case separately.

The large run reports elapsed time and resident memory sampled at each checkpoint. Its nine timed searches alternate between partial and full pages so the previous count cannot satisfy the next wait. Timings include Accessibility polling and reflect the current machine. To investigate stalls, attach Instruments’ Time Profiler to the displayed Whisk process during the run and inspect the main thread and Hangs track. Exercise the log past its history limit. `LogPanel` wraps an AppKit table so an update formats only visible rows. Test clearing and following the log when changing this code.

## Before releasing

Use throwaway data. Include an unrelated destination sibling, a hidden item inside a selected folder, a file replacing a directory, and a pair of equal-length files with matching timestamps but different bytes.

- Check buttons and shortcuts in both directions. Click the current direction twice. Confirm that a pending SSH login blocks transfers and Disconnect returns to the previous local folder.
- Check **Delete extra items** in a preview. The sheet stays open, the rows turn red, and the button names the count. Try an extra folder with several files and check that the larger count needs another click. Clear the box and check that nothing transfers. Compare the new review with the original. Review hidden changes, filter by action, cancel and check the original bytes. Edit a reviewed item and confirm that a fresh preview is required.
- Verify the file-versus-directory conflict blocks every write. Verify the scope, refresh, and live log. Try checksum comparison and cancel a large copy. A cancellation cannot roll back completed work. Inspect the destination for partial changes or a temporary file.
- Try same-folder, parent, child, symlink, and case-alias paths on both case-sensitive and case-insensitive volumes. Check that distinct, safe sibling copies still work.
- Check keyboard focus, hidden-only folders, Trash and permanent-delete prompts, Light, Dark, and System appearance. Verify the packaged app using the release guide.

## Two-Mac Whisk check

Use a trusted second Apple silicon Mac with noninteractive SSH and an active Thunderbolt Bridge. Build [the packaged app](../docs/app.md#build-from-source) first. The tests create disposable folders and may leave the private versioned helper installed on the peer. Run from a session with access to the physical network. Use the peer’s SSH name so automatic route verification runs.

```sh
PAIRSYNC_TEST_PEER=other-mac.local \
PAIRSYNC_TEST_WHISK="$PWD/../dist/Whisk.app/Contents/MacOS/whisk-engine" \
PAIRSYNC_TEST_THUNDERBOLT=1 \
swift test -c release --filter 'QuickCopyTests|WhiskDirectoryTests|PeerTests'
```

Check for passes of the Thunderbolt selection and boundary tests, `WhiskDirectoryTests.testNewTree`, `WhiskPeerTests.testArchiveOverThunderbolt`, and `WhiskPeerTests.testVerifiedDirectAndSSHRoutes`. Missing environment variables skip hardware cases. The workspace receipt test uses the isolated loopback home. The standard fixtures include 2,048 files and a 268.435456 MB archive. See the [benchmark instructions](../docs/pairsync-benchmarks.md#reproduce) before opting into larger runs.
