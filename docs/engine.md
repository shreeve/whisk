# Whisk 0.4 · unified synchronization engine

**Development status.** Whisk is the Rust engine. The Mac app is its SwiftUI client. The [C interface](../include/whisk.h) holds the review and single-use authorization inside Rust. Swift presents decisions, gathers consent, and requests execution. A new CLI, terminal UI, website, and second GUI are outside this work.

The 0.4.0 library provides [comparison](#local-comparison-in-the-development-library), [Copy](#reviewed-local-file-additions), and [Update and Mirror](#update-mirror-and-remote-jobs). The destination runs the same writer for local storage, SSH, and verified Thunderbolt. The [standalone CLI](../README.md) implements addition-only copy. [Physical measurements](benchmarks.md#whisk-04-reviewed-engine-physical-thunderbolt) include both paths.

## Local comparison in the development library

```rust
use whisk::job::Cancellation;
use whisk::sync::{Request, Scope};

let cancel = Cancellation::default();
let mut request = Request::new(source, destination, Scope::All);
request.quick_mode = false;
let review = request.compare(&cancel)?;
for row in review.page(0, 100)? {
    println!("{:?}: {:?} ({:?})", row.path, row.action, row.reason);
}
```

Pass two existing directory paths with no symbolic-link components. Use `Scope::Selected` for exact top-level source names. Call `compare` on a worker thread and keep a clone of `cancel` to stop that job. The default mode is `Update`. `Copy` reports occupied targets, and `Mirror` lists candidate removals. Only eligible filesystems use the Quick Mode shortcut; `summary().quick_mode_available` reports that capability. Read counts are logical bytes requested by the content checks on each side, including repeated probes.

The [planner](../src/sync/plan.rs) joins one pair of sibling lists at a time. For two local folders, [workers](../src/sync/ahead.rs) list the next folders and compare their files ahead of that join. They take a changing folder as they find it, and list one they cannot read as skipped. Between computers, the source [streams its listings](../src/sync/remote/listing.rs) in the same order in windows of up to 16,384 entries. The receiver reads its own side of each window and asks for digests, all at once, only where the listings cannot decide. Change times are compared after correcting for the difference between the clocks, and not trusted when it exceeds five seconds. The [review store](../src/sync/store.rs) retains each decision and both version stamps. Above 1,024 rows or 262,144 encoded bytes, it spills checksummed blocks into an anonymous scratch file outside both roots. A small block index and decision bitmap remain in memory. `page(offset, limit)` returns up to 1,024 owned rows. Both `page` and the `rows()` iterator can report I/O errors. Discard the review on any error.

[Wide listings](../src/sync/scan/siblings.rs) spill sorted runs when another entry follows 32,768 rows or 8,388,608 bytes of names and link text. Merge raw names with a 256-row page per run and up to 1,024 rows per side per join window. On macOS, check folded names across the union, including unselected siblings. A collision anywhere invalidates the whole review. Peak memory still depends on run count, pending directories, hard-link groups, and selection size. Browsing retains the displayed directory in the client.

The review covers data forks, literal link text, permission bits, modification times, and supported extended metadata. Regular files and symbolic links can replace each other. Whisk preserves and verifies setgid on directories, with group ownership determined by the destination. Directory type changes, unsafe link groups, setuid entries, and setgid on non-directories remain conflicts. Each entry is observed individually; there is no tree-wide snapshot.

For a new setgid directory, macOS can silently strip the bit when the private staging parent belongs to a group the receiver cannot use. Whisk checks this on the empty private directory. If macOS strips the bit, Whisk assigns that new directory to the receiving account’s effective group before installing metadata. It never changes the group of an existing destination or source. The receiver checks the exact final mode.

The scanner stops on an encountered `.whisk-transaction` directory, overlapping roots, mount boundaries inside the tree, or an incomplete listing. On macOS it rejects ambiguous case and Unicode spellings and inhibits hydration on every listing thread. Linux discovery uses `openat2` and requires mount IDs for roots on the same device (Linux 5.8 or newer). Quick Mode recognizes APFS, Btrfs, XFS, and tmpfs. See [local comparison measurements](benchmarks.md#whisk-04-development-library-local-comparison).

Each worker collects siblings in a vector, sorts once by raw name, and rejects duplicates. The planner merges the sorted lists. Each Darwin thread reuses one 65,536-byte `getattrlistbulk` buffer. Child walks start at the pinned root descriptor. The filename collision check covers both full listings before selection. If every name is ASCII without uppercase letters, the comparison keys already match the raw names. Otherwise, fold each distinct spelling once across both sides. See [recursive discovery timings](benchmarks.md#recursive-listing-and-review).

The join limits comparison evidence to 1,024 source rows at once. On APFS, a regular file with `EF_NO_XATTRS` and no BSD flags except optional `UF_TRACKED` can avoid extended metadata inspection when the other file also qualifies. Missing or inconclusive bits require ordinary inspection. Quick Mode bypasses data reads only. Four workers process windows containing at least 32 eligible local file pairs in sufficiently wide APFS directories.

Local Update and Mirror workers can compare short probes concurrently on files of any size. A whole-file round above 1,048,576 bytes holds one lock across both reads. While it is busy, workers leave unopened large pairs for the ordered join. The join compares each deferred pair from the beginning. A worker that started a probe retains both descriptors through the final checks. A poisoned lock fails the review. See [local APFS trials](benchmarks.md#local-apfs-probe-scheduling).

Directory enumeration, comparison, local staging, remote receipt of files, and verification join every started worker on failure, including failure to start another worker. The planner drops its request senders and reply receivers before joining directory readers so a reader waiting on either channel can exit. An error in the caller or an earlier worker takes precedence over a later worker panic. No partial batch supplies evidence for an approved review or successful receipt.

Remote endpoints compare digests in batches of at most 128 candidates. Each mismatch removes the file from subsequent content and attribute rounds. At 32 or more active candidates, each endpoint uses up to four workers for metadata or for content rounds where every requested range is at most 1,048,576 bytes. This allows concurrent 16,384-byte probes on large files. A larger whole-file read keeps that round sequential, even alongside short probes. Both endpoints preserve request order and check the descriptor and name after reading. See [probe measurements](benchmarks.md#scheduling-remote-probes-by-read-length).

The caller and a source worker list paired directories concurrently. A directory on only one side is listed inline. With two APFS roots and at least eight directories still pending, Whisk can assign two more readers to one upcoming pair. The eight-directory threshold is provisional. Prefetched listings wait for their normal traversal turn and are revalidated before use. This limits concurrency to four listing threads, including the caller, and adds at most one pair of sibling lists to peak memory. A single very wide directory can still be expensive.

### Rust walker review

Keep the native scanner. On APFS it can collect a complete regular-file version with the directory listing. Whisk also requires explicit errors, raw link text, protected descendants, and stable row order. Source review on December 20, 2026 identified the following techniques to test. The comparisons below concern implementation choices; the measurements in this repository time Whisk.

| Implementation | Decision for Whisk |
|---|---|
| [walkdir cursor](https://github.com/BurntSushi/walkdir/blob/b060d3a17dc1cae51281120a711aa24c55487899/src/cursor/traversal.rs#L940-L965), [kartta](https://github.com/GaijinEntertainment/kartta/blob/8f73387accaaa23c6c5a5afb6dbb9cce00933247/crates/kartta-walk/src/bulk.rs#L20-L76) | Open children relative to pinned descriptors, reuse scan buffers, and sort siblings once. |
| [rsdirstat](https://github.com/rikshot/rsdirstat/blob/9b8fc0f374d26ba47abd9989d568049d4e234b8c/crates/macos/src/scan.rs#L330-L359), [dfdu](https://github.com/jordond/dfdu/blob/bae9f490310dcc7eb80cdb7d430ed7e028fd6b61/crates/dfdu-sys/src/bulk.rs#L98-L174) | Check packed fields before fallback lookup. Refuse mount points, automount triggers, and incomplete common masks. Test compact name storage if wide listings dominate memory. |
| [dua-core](https://github.com/Byron/dua-cli/blob/7d6341390da970f56225d659dbfbe1be66598f10/crates/dua-lib/src/macos/mod.rs#L330-L398), [jwalk](https://github.com/Byron/jwalk/blob/a5b1ea634fcacee06f7ef6e9411e0cfecfccb128/src/core/read_dir_iter.rs#L31-L74), [ripgrep](https://github.com/BurntSushi/ripgrep/blob/3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f/crates/ignore/src/walk.rs#L1703-L1759) | Compare bounded directory scheduling with the paired worker baseline. Keep result consumption in planner order. Walk one-sided subtrees inline to avoid dispatch followed by an immediate wait. |

## Reviewed local file additions

Use `Mode::Copy` before comparing. Present the whole review and obtain consent. Call `review.approve_copy(&current_request)` with the live pane revisions and settings. Save `approved.id()` before calling `approved.execute(&current_request, recovery_dir)`. Both calls consume their input handle. Cancelling the comparison token also cancels the approved job. See the [executable fixtures](../tests/approved_copy.rs).

The [writer](../src/sync/apply.rs) accepts directory trees, regular files, hard-link groups, and literal symbolic links. Every selected top-level target must be absent. The [private stage](../src/sync/stage.rs) uses an eligible APFS source clone or a buffered copy. It checks size, permissions, timestamps, and identity. Buffered staging copies data extents and checks hole boundaries after writeback. It stops if the destination cannot reproduce them. Ownership follows the destination account.

**Short sparse gaps.** APFS can fill short gaps when flushing writes. Local and remote macOS receivers record the gaps between data extents, including gaps at either end of the file. The first 1,024 fit in memory; larger lists spill to an anonymous file. After writeback, the receiver uses `F_PUNCHHOLE` only where allocation overlaps a recorded gap in its private file. It flushes any repairs and checks the complete extent layout before applying metadata. Allocated zero bytes remain data.

**Metadata.** macOS supports extended attributes including quarantine, streamed resource forks, and ACLs. Whisk transfers only `UF_HIDDEN` and `UF_NODUMP`. Document tracking (`UF_TRACKED`) and storage compression (`UF_COMPRESSED`) stay local. Whisk excludes both from comparison, preserves the destination’s local bits when changing flags, and rejects them on the wire. Local writers reuse the descriptor metadata checked for file type and link count. Protected and unknown flags produce an error with the blocked bits and the path when available.

An eligible APFS clone can retain compression. Buffered and remote copies read the logical bytes of compressed files because their data can live outside the ordinary extent map. The receiver never installs a compression record from a peer. `com.apple.provenance` belongs to each host. Whisk excludes it from comparison and transport and uses buffered staging where cloning would copy it. Linux handles `user.*` attributes. Unsupported representations fail closed. The [peer codec](../src/sync/remote/attrs.rs) stages metadata, waits for the source acknowledgment, and checks the destination descriptor before applying changes.

**Protected folders.** The macOS `everyone deny delete` ACL can block a rename. On permission denial, Whisk retries only for a newly staged directory with that single explicit rule. It pins the directory, marks the transaction, removes the rule for the exclusive rename, and restores and verifies the ACL through the same descriptor even if the rename fails. A crash between rename and restoration can leave the new folder without its delete protection. The extra `restore-delete-acl-<inode>` directory blocks acknowledgment and archive until manual inspection and repair. Cancellation can remove the rule from a checked, empty private copy for removal. These operations never change the source or a displaced destination.

**Conflict isolation.** `skip_conflicts` consumes a blocked review and compares again. The receiver must reproduce the reviewed identities and decisions, protect the conflicts, their descendants, and affected aliases, and recalculate totals and empty-source consent. The returned review requires separate approval. Skipped conflicts are recorded in the receiver's journal. Filters cannot alter scope.

Group selected regular files by source device and inode. An unrelated conflict does not withhold a selected name just because another source alias is outside the selection. Withhold the group if the reviewed names disagree on the destination inode or action, or if a blocked source directory could hide a missing alias. Require every changed destination alias in the review. The push controller derives the same protections independently. Protected names never count as live Mirror witnesses.

### Streaming Copy

Every Copy review is inventory only. The source rejects content and metadata
`HASH` requests for Copy, including a single selection that falls back to a
full inventory. Update and Mirror use these requests during comparison.
During Copy execution, `DATA` includes metadata and the optional independent
verification digest. The source rejects separate `META` and `FULL` requests
for Copy. Update and Mirror use `META` for in-place changes and may request
`FULL` only when independent verification is enabled.

`Request.stream_copy` (C request mode `copyTree`) requires Copy, one explicit literal name, and no exclusions. A checked join of the two parent listings establishes spelling, absence, and source identity. Only a new owner-writable directory can produce `summary.streaming = true`. This one-row approval covers the selected root and its descendants as discovered. Ordinary previews, occupied names, other selections, Update, and Mirror keep their complete reviews.

Save the approved ID and receiver location before execution. Under the private lock the receiver writes, flushes, and checks a reservation binding the ID, destination device and inode, and literal root. An interrupted reservation is inspectable only under `.whisk-preparing-<id>`. Report the unsealed root as uncertain. Never use it to acknowledge, archive, dispose, or claim completion.

Detailed inspection walks the reserved private tree with checked directory listings. Count each retained name, count the logical bytes of a hard-linked file once, and count literal link text without following it. These measurements describe private storage at inspection. The unfinished source inventory has no known total. A receipt-only lookup skips this walk. Preserve the private folder and its locator for manual review.

For an incomplete receipt with uncertain entries and zero planned bytes, the app shows just the confirmed publication count and bytes in the inspection sheet and log. The same conservative display applies to an uncertain all-empty job. The display has no effect on recovery permissions.

After discovery the receiver rechecks the private location, reservation descriptor, and name and writes the ordinary complete intent from offset zero. The file and both directory syncs apply to this complete intent before activation. A partial rewrite or failed preparation sync bars publication. Only process interruption is covered; loss of power can also lose the provisional record.

The [source worker](../src/sync/walk.rs) uses checked directory listings, wide-directory spill, and alias checks. Each directory must retain its approved device, inode, and mode. Sample the listing version when the directory opens and require a stable enumeration. A temporary file removed before that listing never enters the inventory. One page of up to 128 rows can wait in the queue while the receiver installs another. Remote `WALK` follows execution authorization and the approved root request. The source offers exact path/version pairs via `PAGE`, authorizes each payload once, and ends with `WEND` and a checked row count. Only multiply linked regular files can carry unused payload authority across pages. Their selected aliases are resolved together after discovery.

Before offering any child of a directory, the worker can discard one unstable enumeration if the open directory still has the same identity and mode. Recheck the endpoint and ancestors and reopen for a fresh inventory. A second change stops the job and identifies the relative directory. Cancellation, access errors, identity changes, and permission changes do not qualify. Never replay a page, payload, or approved write.

The worker hands off the first partial page with a nonempty, independently readable file at the end of its directory listing. Full pages of directories and deferred hard links do not consume this opportunity. If an offered directory disappears before its listing, remember that omission through validation even if the inode returns. Local jobs withdraw it from the totals. Remote sources return `Missing` for it in the receiver's version check. Never publish an empty placeholder for an unexamined subtree.

The [receiver](../src/sync/apply/stream.rs) checks scope, parent order, device, mode, and type while feeding the shared staging workers. A macOS receiver checks remote sibling spellings across pages, including protected special names. Checksummed stores preserve directories, files, links, skipped special files, and optional digests until the journal counts are known. A late conflict stops the entire addition. A disappearing or unstable file follows the normal withdrawal rules. Reconcile every journal row, omitting source queries for withdrawn rows. A source can change between listings; stop writers for a point-in-time copy.

`Streaming` reports logical bytes processed and provisional counts. The first nonzero byte budget goes to the sender before the first payload. During a long file the sender advances even when the latest receiver count covers only the preceding page. The `Staging` transition supplies the full totals, subject to any last withdrawals. The app shows those totals and keeps the progress bar indeterminate through validation and placement: all bytes have been staged, and the folder appears in a single rename. Receiver confirmation still determines completion.

During an early stop, check pending slots and hard-link groups separately.
Remove literal links before regular files. From 256 regular-file records,
up to four workers claim one record at a time from a shared reverse iterator.
Each removal checks the recovery path, transaction directory, private tree,
live parent chain, single-link name, and staged version. An open descriptor
can survive a move. Stop further claims on error and join the workers before
removing directories in reverse order. A worker already inside an unlink
can finish; the path checks and unlink are separate system calls. Preserve
the preparation on any cleanup error. For remote directories and literal
links, receive the complete metadata and final source acknowledgment before
creating a private name. If a macOS directory inherits a different group,
check the pinned directory and its name after probing setgid. Use that
version if cancellation interrupts metadata installation. Before each log
removal, check the container, remaining inventory, and exact log version.
Check the container again before removing the empty directory.

### Tree publication

**One new folder.** A selection of one absent owner-writable directory with additions only uses the same private tree for Copy, Update, and Mirror. Build each hard-link group from one independent staged file and the reviewed names in the tree. An unselected source alias never creates a destination name. A partial withdrawal of a staged group stops publication. Check each source and private entry, remove only verified withdrawn slots, count each directory’s children, and restore directory metadata from the leaves up. Persist late withdrawals before activating the journal. After activation, recheck each sealed directory, child count, and descendant version. A root timestamp alone cannot detect an edit inside a nested folder. Recheck the selected source, the sealed root, and the destination identity, then publish with one exclusive rename. The first visible name contains the complete staged selection. Inspection distinguishes an intact private tree from a visible tree even if the process stops before the first installed row. A changed directory mode or mtime blocks acknowledgment.

Moving a directory across parents can require write access to that directory. Read-only roots use per-entry publication. Read-only descendants can be sealed privately. If the selected source disappears at the last check, return the intact transaction to preparation before dismantling it. Restore private access only on exact sealed directories. Flush the complete skip record before reactivating the journal.

**Streaming Copy on APFS.** For each private validation pass, build a fresh
manifest from the staged versions of single-link regular files under one
parent. Match literal names against sorted 64-byte records, and mark each
observed file once in a bitset. Compare device, inode, link count, size,
permissions, and both timestamps at nanosecond precision. Open the ancestor
chain by identity before and after a packed read and compare its versions.
Sealed ancestors must also match their recorded versions. Reject incomplete
or duplicate evidence. Keep the independent directory counts, individual
directory and link checks, and checked withdrawal of missing sources.

Use packed reads for 64–4,096 eligible siblings with at most 262,144 name
bytes. Check pending files before an individual link check and use
individual lookups for the rest of that sibling run. Check cancellation
while counting children before sealing and publication. Cleanup and
recovery still count every child. Short or overflowing runs use individual
lookups. If the first bulk
call is unsupported, check the entire pending run individually. An error
after enumeration starts stops the job. The manifest never grants access
to a source, authorizes removal, or supplies evidence to a later pass.

Check the source endpoint path on both sides of the sealed descendant pass. An open source descriptor can still resolve the selected folder after someone moves its parent. A changed endpoint stops publication and preserves the active journal. Local Copy checks the path directly; remote `STAT` checks it before and after serving the requested versions.

**Multiple new folders.** Select up to 128 absent, owner-writable directory roots with additions only, no anchors, and no hard-link groups. Seal each root separately. Recheck each private inventory, source root, destination, and journal location before its exclusive rename. Each folder appears whole, in review order. A stop can leave some siblings visible and the rest private. If a source disappears after another folder lands, persist the omissions and keep the active lock through checked cleanup. Reconciliation accounts for every surviving private name.

For one or more eligible new folders, Update and Mirror may also select unchanged regular files beside them. Every selected name must be accounted for. Matching files stay outside the private tree and publication counts. A selected file requiring a write, an existing directory, a deletion, or a hard-link group spanning roots requires per-entry publication.

**Other selections.** Each new directory starts as an empty, owner-only slot. Publish parents first, then regular files, then links. Restore directory modification times and permissions in reverse order after installing children. The owner needs read and search permission on the reviewed directory. Reopen each component relative to the previous descriptor, checking its device and inode. Directory timestamps and link counts can change as children come and go. The identity indexes consume memory proportional to directory paths. A cancellation or failure during per-entry publication can leave a partial tree with owner-only directories.

**Scheduling.** With two local APFS roots, batches of 32–128 regular files up to 1.048576 MB each use four staging workers. Remote batches of up to 128 regular files use four receiver workers if at least 32 files fit the 65,536-byte buffer. A worker claims the next request, result slot, and complete reply together, then installs the private file independently. Each worker buffers at most one payload. Larger files stream under the parser lock while prior small installs can finish. Resource forks and large attribute blocks keep the parser lock through installation. Stop on a failed response, join every worker, and account for completed slots in request order before checked cleanup. See [receiver trials](mixed-scheduling.md) and [reviewed Copy timings](benchmarks.md#whisk-04-development-library-reviewed-recursive-copy).

**Directory checks.** On macOS, each reviewed tree retains the most recent parent chain up to eight components deep. Reuse requires an exact match of the complete parent spelling. Check every live name, type, device, inode, and link presence relative to its pinned parent without following links. Deeper paths use a descriptor walk. Linux uses `openat2` with mount checks. Finalized directories and sparse output use `fsync`; the same-volume recovery journal retains `sync_all` at publication and commit boundaries. Buffered completion does not guarantee survival of a power loss.

**One pass.** Without `verify_content`, a [local pass](../src/sync/direct.rs) or a [pass from a peer](../src/sync/remote/pass.rs) applies the approved review directly: `ApprovedCopy::sync`, `RemoteApproved::sync`, `Request::copy`, and `Endpoint::copy`. It writes no journal. Every name keeps its complete old or new contents, because each file is finished beside its name and then renamed. Copy each item as it is now, list anything that vanished or cannot be read, and delete only reviewed extras whose identity still matches. Between computers, requests travel in groups of up to 64 items without waiting for replies, and the source answers in order. It checks every requested path against the approved scope. Both roots must still resolve at the end, or the pass fails rather than reporting a lost drive as skipped items. A process killed outright can leave one `.whisk-` file per writer beside its destination.

**Verification.** `request.verify_content` defaults to `false`. Set it before comparison for independent source and stage rereads. Local checks compare bytes directly; remote checks compare XXH3-128 digests. Retain the digest in the journal. Reread the installed file against that digest before committing: rename changes ctime, so a same-size edit with restored mtime at the publication boundary can otherwise go undetected. Batches of 32–128 installed files up to 65,536 bytes each use four workers. These reads include logical holes and cloned data. Receipt queries recheck installed versions without repeating the payload reads. This is an accidental-change check. It provides no power-loss durability guarantee.

After remote Copy publishes, one worker can check the next 128 source versions while the receiver reconciles the current page. A synchronous handoff limits the lead to one page. Errors terminate the ordered stream. Update and Mirror keep their checks inline. This overlap leaves the prepublication checks and the final root lookup intact.

**Links and skips.** Publish regular files first, then symbolic links. Copy link text byte for byte, including absolute paths, repeated separators, loops, and dangling targets. Never dereference the target. Check link mode, supported attributes, and modification time without following it. Regular-file aliases use one independent staged payload per source inode. Logical byte counts include every reviewed alias.

Skip source named pipes, Unix sockets, character devices, and block devices. Protect the corresponding destination entry and all its descendants. `review.summary().skipped` counts these source entries, and `review.skipped()` returns the relative paths and types. Show the count at completion and log every `CopyOutcome.skipped` entry, including a job that copied zero items. Reopening the job recovers the same list. User exclusions and unchanged matches do not count as skipped special files. A regular source colliding with a destination device is a conflict.

**Live folders.** Reviewed Copy holds open descriptors for the source and destination without locking either. Unrelated additions and removals after review do not invalidate the job or expand its scope. Whisk rechecks root identity, the approved source version, and the private stage. An exclusive rename protects a newly occupied target. A stale version at initial validation, replacement inode, permission change, lost root, unreadable entry, or damaged stage remains an error.

During private staging, a detected in-place edit to a single-link regular file permits one retry with the same identity, length, and permissions if the slot is vacant. Detected size changes, repeated edits, and edits after the intent is sealed become `changed source` skips before publication. Subtract their reviewed bytes and entries. An ambiguous I/O error, inconsistent partial stage, or failed content check stops the job. An edit detected after publication prevents acknowledgment. No transfer is replayed on another route.

If a reviewed file or link disappears before publication, skip that name, leave its destination alone, and continue. `execute_with_totals` reports the initial `CopyTotals` and subtracts one entry and its logical file bytes once per disappearance. A link contributes zero bytes. `CopyOutcome.planned` and `bytes_to_copy` reflect the adjusted work; `published` and `published_bytes` count verified additions. The journal records `missing source` in the skip list. If the source disappears after publication, keep counting the verified copy. A vanished name never authorizes deletion. Initial scans still require a complete listing and valid selection.

Use an owner-only recovery directory on the destination volume. It can be inside either tree only if the job cannot reach it: no selected item contains it, or it is named `.pairsync-recovery` or `.pairsync-recovery-<uid>`, which listings always omit. Neither tree can be inside it. Only that directory has an advisory lock, to serialize access to the journal. For an approved app upload, `whisk_remote_recovery` prepares storage on the existing channel. The receiver uses `~/.pairsync-recovery` on the home volume and `.pairsync-recovery-<uid>` at the mount root otherwise. Select a directory below that root. Persist the returned path and job ID before execution. Lookup on a fresh handle never creates a directory. The receiver reports `pending` under the same lock as inspection.

**Interruption handling.** The [journal](../src/sync/journal.rs) records slot identities before publication. Chained checksums detect damaged records. Each encoded line must fit in 32,768 bytes, checked before activation for paths and link targets. `inspect_copy(destination, recovery_dir, job_id)` checks the recorded names, destination identity, and installed versions without retrying the copy. The result counts published, staged, and uncertain entries. Only a committed job whose live entries check out returns `complete()`.

Assemble each JSON record, checksum, and newline before submitting the line to the buffered writer. This keeps a buffer-capacity flush between complete records. An operating-system short write, damaged checksum, or truncated line can still leave unreadable evidence. Preserve the job and reject the log in those cases.

- A `.whisk-preparing-…` directory has made no visible changes. Before dismantling a private tree, match its container to its pinned descriptor under the checked transaction. On cancellation or a broken stream, remove an incomplete regular file only if the open descriptor and the single-link private name still agree. Retain the leader's identity even on failed verification. Check private hard links including aliases created ahead of the current review batch. Preserve substituted names and any uncertain preparation.
- `whisk_execute` can return `unpublished: true` with an error only if this job stopped before creating a private job or successfully discarded its preparation. For uploads, the receiver sends `NONE`, the exact approved job ID, a cancellation flag, and the diagnostic. A lost or truncated reply, a missing receipt, or an unsuccessful cleanup leaves the outcome unresolved. Keep the ID and inspect the same destination. Never infer a clean stop from cancellation alone.
- On macOS, SSH input writes suppress `SIGPIPE` on that descriptor only. On a broken payload write, the sender can still read the receiver's diagnostic from the same SSH stream for up to two seconds. It consumes complete queued `DATA` requests within the batch without answering them. Only a complete matching `NONE` can confirm cleanup. A full disk or quota permits cleanup of an incomplete private file only when the name still matches the open descriptor and has one link.
- On a fresh handle `whisk_check_receipt` reconciles a lost execution reply under lock. A push uses `INFO` over the pinned SSH connection. Recheck both logs, the journal folder, recovery root, and destination identity before returning the result. Retain all skipped paths for paging. This operation builds no per-entry display evidence and grants no acknowledgment, archival, or disposal authority. Start an explicit `whisk_inspect` (`VIEW` for uploads) for those actions.
- An entry starting with `.stage-` in the private recovery directory blocks a new job. Keep it intact. It has no Whisk receipt that can authorize cleanup. Verify its origin and contents separately.
- `.whisk-transaction` marks a job which may have published a subset. It blocks further Whisk jobs using this recovery directory. A valid checksummed header identifies the outstanding job in the interlock error. Preserve it and inspect both trees. Missing or damaged evidence is an error. Automatic repair, rollback, and replay are disabled.
- After inspecting a pending job and obtaining explicit consent, call `acknowledge_interrupted_copy(destination, recovery_dir, job_id, &outcome)`. It checks the evidence again, refuses uncertain or changed outcomes, and moves the transaction to `.whisk-interrupted-…`. This releases the interlock and preserves every private slot. The job remains incomplete. Start a fresh review for any remaining work.
- `inspect_recovery` collects path evidence, journal bytes, and private logical sizes. `manage_recovery` rechecks the inspected versions under lock. Explicit archive of an uncertain pending job preserves every private slot and releases the interlock without certifying completion. Unreadable evidence, a restore marker, or changed observations block release.
- Evidence pages show uncertain, staged, and published entries in that order. A per-entry rename changes the shared change time of every hard link. Without a matching installed version, treat the affected aliases as uncertain, including a private alias of a visible file. A single sealed-root rename preserves child versions. Duplicate job IDs across active and named folders block inspection.
- Evidence spills to anonymous private storage in checksummed blocks at 64 rows or 65,536 encoded bytes. Each page contains up to 256 entries. The block index and hard-link bookkeeping scale with the job. Cancelling the inspection releases its evidence and management authority once any in-flight call returns. Skipped paths stay available for log paging. After an action reaches the receiver, loss of its reply requires reinspection.
- `.whisk-complete-…` retains the operation records for outcome queries, with no file copies. Explicit disposal requires a verified complete outcome, no active transaction, and exactly the two private single-link logs. Whisk checks both files and exclusively renames the folder to `.whisk-disposing-…` before removing either. An interrupted cleanup can leave that private folder; it cannot represent a valid receipt. Never reuse a leftover folder for another deletion. No automatic expiry or removal of uncertain data.

Remote Mirror uses counted `MISS` requests for source absence in preflight, prepublication validation, and reconciliation. Each batch has at most 128 paths. A positive reply requires every name to be absent beneath the checked parent. Publication asks separately for each removal and rechecks a reviewed source witness unless empty-source consent applies.

## Update, Mirror, and remote jobs

`review.approve_sync(&request, authorization)` requires an unblocked Update or Mirror review. `SyncAuthorization` binds the deletion count to the exact review. Occupied mutations require confirmation that the destination is quiescent. Mirror requires separate consent for an empty source. If the last reviewed source child disappears, stop before deleting an extra. Recheck source absence before every removal. Protected children protect their ancestors.

Exchange replacements with private slots, check the displaced versions, and retain them until reconciliation succeeds. Remove reviewed extras privately, children first. Unchanged data can receive metadata in place. A regular-file hard-link group must map one-to-one with every destination alias reviewed for the same change. For a metadata-only change, recheck every name, update the inode once, and verify each alias against the resulting version. External destination aliases, topology changes, and ambiguous partial groups block mutation. See [reviewed sync tests](../tests/approved_sync.rs).

Use [`Endpoint::compare`](../src/sync/remote.rs) for either remote direction. Supply the trusted helper artifact, authenticated host, direction, optional pinned SSH master, and explicit route. SSH carries control and completion. The verified bridge carries file extents on one TLS connection. The sender and receiver reuse up to 8.389 MB and 67.109 MB of payload buffers respectively. The writer pipelines up to 128 ordered requests within a 32,768-byte command limit. It batches source checks, then checks each publication unit immediately before its rename. For a single new folder, child checks span the validation pass and the root gets a final check. An unlocked source can change between a child’s last check and publication. A live copy cannot provide a point-in-time snapshot. Reconnect only to inspect a lost acknowledgment. Never replay the transfer automatically.

Within a `DATA` reply, announce a span after reading its first block. Each further 1,048,576-byte block or final fraction starts with a continuation byte. A zero ends the partial span and requires an explicit source change message. `GONE` removes a checked partial slot, `EDIT` reports an unstable source, and `REDO` supplies one eligible revised stamp. A short network read, malformed message, or changed identity stops the job. Version checks distinguish initial stale reviews, pre-publication skips, and edits to published sources.

## One job from selection to acknowledgment

```text
The app: panes, selection, direction, Quick Mode, Delete Extras, review
                            │
                     Whisk library
                  session + job handle
                            │
       source listing ──┐   │   ┌── destination listing
                        └─ join ┘
                  content checks as needed
                            │
           immutable plan → authorization
                            │
       recovery lock + journal → stage → check → publish → verify
                            │
               record outcome → refresh

Endpoint I/O: local descriptors | authenticated SSH | verified Thunderbolt TLS
```

The same code decides what changes on every route. Each endpoint opens its own files. The remote peer runs the same Rust endpoint implementation. Whisk owns error handling, progress, cancellation, and the final result. The app owns UI consent, security-scoped bookmarks, pane revisions, window state, Quick Look presentation, and local Trash integration.

`whisk_job_progress` reads the active job without waiting on its execution lock. During `Preparing`, entries count comparison decisions, then start again for preflight checks against the approved review. The byte count measures staging work, including partial writes. Logical totals adjust at batch boundaries for sparse holes, clones, aliases, retries, and skips. The receiver sends an SSH update between requests when the phase changes or at least 100 ms have elapsed. Publication reports installed entries. The final check is indeterminate until the receiver returns its verified receipt.

The [C-compatible interface](../include/whisk.h) binds Swift to the Rust library. `whisk_page` addresses the full review. `whisk_action_page` counts offsets within one action, in review order. During the required path and totals checks, Rust records cumulative action counts every 256 rows. That costs about 0.25 MB per million rows on a 64-bit Mac. A sparse filter seeks directly to matching blocks and checks their contents before returning rows. Approval consumes the full plan and drops this display index. No index survives into another comparison.

Receipt JSON contains the last 256 skipped entries and the exact count. `whisk_skipped_page` exposes every recorded path and type in pages of up to 256 on the execution or inspection handle. The existing `whisk` binary and `ptar` and `ring` examples stay buildable. Preserve raw operand bytes, destination slash semantics, exact selections, deterministic archive order, and no-replace publication. Never turn an existing copy invocation into a sync.

Limit 0.4 to local jobs and jobs with one remote endpoint. Treat [plan::Plan](../src/plan.rs) as the CLI operand parser. Translate its placement and filters into an additions-only request. Once that request passes the existing copy tests, route [copy_with_route](../src/lib.rs) through the job API. Replace `copy_local` and `ssh::copy` as independent controllers with endpoint operations. Project the job outcome into `Report` and CLI events. Keep signal handling in `src/main.rs`. No interface gets its own scanner or executor.

### Library operations

| Operation | Contract |
|---|---|
| `open`, `list`, `preview_file` | Bind endpoint identity and capabilities. Page literal names. Fetch one bounded, version-checked regular file into a private directory. |
| `compare(request)` | Return a job handle. Request includes ordered roots, pane revisions, explicit scope, action, exclusions, comparison, metadata, and verification policies. No destination mutations. |
| `page`, `summary` | Return typed operations, reasons, protected entries, counts, and logical bytes. Large reviews spill to private storage. |
| `authorize`, `execute` | Bind consent to the exact completed plan, including allowed removals, or to a single approved streaming root with additions only. Consume authorization once. Changes to either pane, direction, scope, or toggle invalidate it. |
| `cancel`, `events`, `outcome` | Per-job cancellation and ordered, bounded events. Query the receiver by job ID after a lost acknowledgment. Report completed and unresolved paths. |

Use opaque handles and length-delimited byte buffers across the Swift boundary. Define ownership and release operations. Keep blocking calls off the UI thread. A cancelled or incomplete comparison cannot authorize writes. A plan fingerprint detects staleness; it grants no authority by itself.

## The decision algorithm

Classify within an approved parent and scope. Missing means confirmed absent. A partial listing, permission error, alias ambiguity, or unsupported representation protects the affected paths. Compare link text without following it. Never open special files or evicted placeholders for data. Protect matching destination subtrees. Resolve hard-link groups and type conflicts separately.

| Condition, first match wins | Data decision |
|---|---|
| Source only | Copy the whole object. An absent directory needs no destination descendant scan. |
| Destination only | Keep for Copy and by default for Sync. Only Sync with **Delete Extras** proposes exact removals for fresh review, applied last. |
| Copy action encounters an occupant | Refuse replacement, including metadata changes. |
| Two regular files with different lengths | Copy whole. No checksum or basis read to decide. |
| Both data forks empty | Skip data. |
| **Quick Mode** enabled and reliable modification times match | Skip data. Use nanoseconds where supported. |
| Remaining equal-length files | Compare XXH3-128 locally at each endpoint using the rounds below. |

Toolbar defaults: **Quick Mode on**, **Delete Extras off**. Quick Mode needs no saved baseline and can miss edits with restored timestamps. With it off, matching timestamps never suppress a content comparison. Uncertain precision goes to content comparison. Never infer transfer direction from which clock is newer. Every data skip still checks required metadata, resource forks, and link relationships. A full match with a timestamp difference updates metadata only.

| File length | R1 | R2 | R3 on survivors |
|---|---|---|---|
| Below 1.048576 MB | — | — | Entire file |
| 1.048576 MB to below 16.777216 MB | First 16,384 bytes | — | Entire file |
| 16.777216 MB and above | First 16,384 bytes | Last 16,384 bytes | Entire file |

These thresholds are starting values. On any mismatch schedule a whole-file replacement, subject to approval. A matching sample never establishes equality. R3 reads from byte zero. Require stable versions across all rounds and check after reads. Missing, stale, duplicate, or truncated results fail the comparison. XXH3-128 is an accidental-change checksum; transport authentication and stage seals have separate requirements.

Compare results in memory locally. On remote jobs, pipeline bounded batches keyed by job, candidate, version, fork, and round. Exchange 16-byte digests and mismatch bitmaps with separate errors. Advance each batch independently. Use the fixed rounds above for the first implementation. Benchmark combined end probes and direct whole-file checks separately. Never suppress R3 on a survivor.

## Source map and implementation order

Reference points: Whisk `b47332b` and PairSync `ebead9f`. All paths in the Swift column are under PairSync’s `Sources/`. The table defines behavior to port; Swift subprocess orchestration, embedded shell/Ruby probes, and rsync output formats need no Rust equivalents.

| Order | Rust ownership in Whisk | PairSync source of behavior | Exit test |
|---|---|---|---|
| 1 | `src/job.rs`, `src/sync/compare.rs`: request, job-local cancellation, decision rules, and digest scheduling | `Sync.swift`, `SyncPlan.swift`, `SyncPreview.swift`, `FileVersion.swift` | Table-driven tests count reads, compare exact actions and reasons, and prove cancelling one job leaves a second runnable. |
| 2 | `src/sync/scan/`, `src/sync/mod.rs`: descriptors, bulk listings, bounded parent joins, plan pages, and approval | `Files.swift`, `PathSafety.swift`, `ComparisonRows.swift`, `SpellingIndex.swift`, `ComparisonIndex.swift`, `ScanProgress.swift` | Preserve 10,000 exact selections, detect Unicode and case collisions beyond 32,768 names, and handle one million rows within measured limits. |
| 3 | `src/sync/apply.rs`, `src/sync/stage.rs`, `src/sync/journal.rs`: private construction, lock, verification, and reconciliation | `Recovery.swift` including `RecoveryPaths`, `WhiskTree.swift`, `QuickCopy.swift`, `Command.swift` | Test exclusive additions first, then metadata, replacements, and reviewed deletes. Reject stale approvals, altered stages, and late arrivals. Reconcile after interruption at each publication boundary. |
| 4 | `src/ssh/`, `src/sync/remote/`: listing, bounded previews, version checks, peer startup, route selection, and full-duplex job control | `Remote.swift`, `Thunderbolt.swift`, `FilePreview.swift`, `Deletion.swift`, `WhiskTransfer.swift`, `ParallelTransfer.swift`, `SFTP.swift` | Same plan on local, SSH, and verified Thunderbolt endpoints. Test push and pull, host mismatch, broken pinned sockets, cancellation, and lost acknowledgment. |
| 5 | `src/ffi/`: expose the tested library to PairSync | `SyncControls.swift`, `Confirmations.swift`, `PreviewSheet.swift`, `FileBrowserViewModel.swift`, `TransferBar.swift` | Review exactly what Rust will apply. Changing a pane or toggle invalidates it. Verify refresh and accurate partial outcomes. |

The Swift column identifies behavior in the audited revision. PairSync uses the Rust operations for reviewed jobs. Keep the audited app as a reference for fixture comparisons; never execute both implementations against a live job.

### Earlier development history

The nine former `revamp` commits through `43ad451` remain reachable through the second parent of `f5d1586`. That merge kept the identical tree of its first parent, `48301b2`. The separate worktree was removed. The following references describe the original design review. For current behavior see [discovery](../src/sync/scan.rs), [planning](../src/sync/plan.rs), [publication](../src/sync/apply.rs), [recovery](../src/sync/journal.rs), and [pinned transport](../src/ssh/engine.rs).

1. **Discovery and review (`031df48`).** Adapt `scan::Root`, `Stamp`, `scoped_pair`, Darwin bulk enumeration, alias and hydration checks, and `Review` with its stale-plan tests. Move hashing out of whole-tree discovery and into the decision table. A changed mtime alone cannot decide replacement. Replace two complete in-memory inventory maps with bounded parent batches and spill. Preserve explicit selections and all unchanged siblings needed for collision detection.
2. **Publication (`031df48`, `e66846e`).** Review `stage_file`, `Transaction`, `check_slots`, `revalidate`, and recorded file identities. Move transaction data outside the selected namespace on the destination volume. Extend manual transaction inspection into an outcome query with persistent per-operation records. Reuse `stage::Ledger` and fresh folder checks from main. Separate them from Undo-only fingerprints.
3. **Routing (`884f412`).** Review `Bridge::reaches`, `bridge_offer_matches`, and queue reporting. Test the actual pinned numeric IP path. Require both endpoints to verify interface, addresses, and authenticated route before choosing the bridge queue.

### First milestone: read-only comparison

Run `cargo test --locked --test compare` for [local integration fixtures](../tests/compare.rs) and `cargo test --locked --lib sync::` for scanner and [range-reader tests](../src/sync/compare.rs). Keep scheduling separate from filesystem I/O so a remote batch can supply the same evidence.

- Exercise 0, 1, and each threshold minus one, exactly, and plus one byte. A source-only addition, unequal lengths, two empty data forks, and a reliable Quick match must perform **zero data reads for the decision**.
- Change the first byte, the last byte, and a middle byte independently. A head mismatch must not schedule a later round. Matching ends with a middle edit must reach R3 and select copy. Verify full digests against independent test vectors.
- Restore the exact mtime after editing. Quick may skip; full comparison must detect it. Touch identical bytes and require metadata only. Inject short reads, cancellation, and version drift. None may become a match or permission to write.
- Join two disposable local directories using this same decision function. Return paged, immutable operations and byte counters. The milestone ends when this works from Rust without Swift, an installed CLI, or a write to either tree.

## Execution rules

**Discovery.** Start with concurrent source and destination walkers and one join. A parent completion marker distinguishes absence from a slow listing. Benchmark up to four directory workers per independent SSD. Share an I/O budget for volumes on one device. Use fresh walks. On two Macs, immediate host FSEvents replay with full history and a synchronous flush missed two confirmed edits in 64 open/write/close trials. A conservative device-relative cursor covered all 128 open and closed trials, but earlier events for the same path can also produce coverage. Never authorize a deletion from a pruned comparison. Reject overlapping physical or browsed ancestry, including loopback aliases. An empty selection requires explicit whole-folder consent.

**Writing.** Reuse `sender`, `receiver`, and `ring` for ordered transport where useful. Preserve stream order under varying worker counts and batch sizes. Use direct same-volume source clones when supported and pooled reads and writes otherwise. No block patching or application checksum pass for ordinary copies. Require complete byte coverage, successful close, fresh stage inspection, and final versions. Offer independent reread verification. A successful transfer alone cannot establish media durability or detect all same-length corruption.

**Publication.** Lock the private recovery directory, reconcile interrupted operations, and revalidate the approved plan before writing. Record intent and staged identities in a private journal before each publication and record the installed identity afterward. Use exclusive publication for additions. A Darwin swap can displace an unexpected occupant after the last check. Require quiescence for occupied-name mutations, check the displaced identity, retain uncertain objects, and stop on ambiguity. Keep dated recovery archives intact; omit Undo and automatic preimage capture.

**Removal.** A missing mount, unreadable source, incomplete listing, changed selection, or unexpected deletion count invalidates approval. Require separate confirmation for an intentionally empty source. After successful copies, recheck the source absence, destination identity, scope, and protected descendants for each reviewed extra. Remove children before parents. Never delete by recursive wildcard. Apply final directory times after child mutations.

**Fidelity.** Negotiate ownership, modes, flags, timestamps, ACLs, xattrs, sparse allocation, hard links, and raw symbolic-link text before writing. Reject unrepresentable required metadata. A Keep job may still require explicit review to replace a conflicting type. Never mutate an external hard-link alias. A preview download is a separate bounded single-file request with no link traversal or executable bits; preserve consent above 25,000,000 bytes.

**Failure.** Stop queued work, join writers, and inspect the journal against live names. Distinguish no changes, completion with skips, cancellation before publication, partial application, failed verification, and unknown outcome. Never retry a partially transmitted job on another route. Remove only verified job-owned temporary files.

## Peer and packaging boundary

The 0.4.0 source build reports `WHISK-8` for standalone copy and `pairsync/0.4.0/engine-15` for the private reviewed engine. Query the latter with `--whisk-engine-protocol`. Its helper lives at `~/.local/lib/pairsync/0.4.0/engine-15/whisk`. The app builds `--lib --bin whisk-engine` and packages that peer as `whisk-engine`. It accepts only `--version`, `--whisk-engine-protocol`, and `--whisk-engine`. Use a matching peer and library. A peer keeps its installed helper until the engine number changes, so raise the number with any change to receiver behavior, then run `PeerTests` against a second Mac. Complete or inspect development journals with the build that created them.

The app builds the static library and helper together. A linked library's `current_exe()` is the GUI process: pass the matching peer artifact explicitly to `ssh::bootstrap`. Verify the package, protocol capabilities, and job binding before mutation. Keep the standalone installation independent of the app.

## Removal and acceptance

The app uses the library, a matching private peer, job-local cancellation, and Rust plan pages. The engine owns SSH browsing, preview downloads, comparison, verification, recovery, and reviewed writes. The app has no rsync, SFTP, or Undo transfer path. Preserve dated archives. The standalone CLI has separate process-level cancellation.

Run the [repository checks](../HANDOFF.md#run-the-checks), the app’s release-mode disposable SSH suite with warnings as errors, and `macos/Scripts/test-volume.sh` on macOS. Check both sides of 268.435456 MB with SFTP unavailable, no standalone helper installed, and rsync invocation forbidden. Check child processes, file contents, metadata, protected siblings, and recovery after cancellation. Evaluate compression on constrained SSH links separately.

Measure invocation through the visible, acknowledged outcome. Record comparison bytes, probe rejections, file opens, waits, peak memory, publication, verification, and cleanup separately. Use disposable mixed trees and unique bulk data, including equal trees, timestamp-only changes, 1% and 10% updates, and 400 GB transfers in both directions. Separate warm and cold results. Compare direct full checksums, the proposed rounds, and combined ends. For speed optimizations seek at least 10% median gain, at most 5% control regression, and zero correctness discrepancies. Do not extrapolate a two-Mac result from loopback. Physical tests require an approved peer.
