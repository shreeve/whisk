# Verify a local copy

Whisk checks the sender and receiver results, archive structure, entry count, and stream byte count. A successful exit can include skipped entries. A standalone special file or a batch consisting entirely of special files produces no destination. Confirm the final counts and inspect any reported skips. It does not include a separate content comparison or a durable media flush. Keep the source until you verify the copy.

The CLI lists each skipped path and type on stderr and includes the count in the normal summary. Quiet mode keeps individual warnings. JSON mode sends one `skipped` event per entry before `complete`. The [reviewed Rust writer](engine.md#reviewed-local-file-additions) also stores the list in its job outcome.

For reviewed Copy, check the adjusted entry and byte totals after any `missing source` or `changed source` skips. A disappearance detected before publication leaves the target name untouched. Whisk validates all reviewed children before publishing a single new folder, then checks the selected root immediately before rename. A child can disappear between those checks. Losing the source after a verified publication leaves the copy in place. Use `inspect_copy` with the saved job ID to check the result after a lost acknowledgment. Neither the source nor destination is frozen during a job.

For independent content checks in the Rust library, set `request.verify_content = true` before comparison. The writer compares staged bytes to the source and checks the published file against the digest from that read. For directories, verify the mode and modification time after the last child is installed. Check sparse extents on volumes that support hole reporting. Check that copied hard links share an inode on the destination and remain independent of the source. Unsupported metadata and unsafe alias changes block publication.

For two stable directories, define this shell function with Python 3. It checks
the complete set of names on both sides, compares regular files byte for byte,
and checks literal link text and hard-link groups within the trees. Stop writers
for the check. Use local, fully downloaded files: reading them can hydrate cloud
placeholders. The check stops at the first difference or special file.

```sh
check_tree() {
  python3 - "$1" "$2" <<'PY'
import filecmp, os, stat, sys

left, right = map(os.fsencode, sys.argv[1:])
for root in (left, right):
    if not stat.S_ISDIR(os.lstat(root).st_mode):
        sys.exit(f"Expected a directory: {root!r}")
groups = {}, {}
pending = [b""]
while pending:
    rel = pending.pop()
    a, b = (os.path.join(root, rel) for root in (left, right))
    x, y = os.lstat(a), os.lstat(b)
    if stat.S_IFMT(x.st_mode) != stat.S_IFMT(y.st_mode):
        sys.exit(f"Type mismatch: {rel!r}")
    if stat.S_ISDIR(x.st_mode):
        names = set(os.listdir(a))
        different = names.symmetric_difference(os.listdir(b))
        if different:
            sys.exit(f"Unmatched name: {os.path.join(rel, min(different))!r}")
        pending.extend(os.path.join(rel, name) for name in names)
    elif stat.S_ISLNK(x.st_mode):
        if os.readlink(a) != os.readlink(b):
            sys.exit(f"Link mismatch: {rel!r}")
    elif stat.S_ISREG(x.st_mode):
        if not filecmp.cmp(a, b, shallow=False):
            sys.exit(f"Content mismatch: {rel!r}")
        if x.st_nlink > 1 or y.st_nlink > 1:
            first = [seen.setdefault((s.st_dev, s.st_ino), rel)
                     for seen, s in zip(groups, (x, y))]
            if first[0] != first[1]:
                sys.exit(f"Hard-link mismatch: {rel!r}")
    else:
        sys.exit(f"Check the skip report for special file: {rel!r}")
print("Names, file contents, links, and hard-link groups match.")
PY
}
check_tree photos backup/photos
```

For a single file, use `cmp original copy`. Check metadata separately. The
standalone CLI copies ordinary permission bits and modification times,
including fractional seconds. It leaves ownership to the destination account
and drops setuid, setgid, and sticky bits. For [reviewed jobs](engine.md),
check that directory setgid survives and that setuid or non-directory setgid
blocks publication. On macOS, also check `UF_HIDDEN` and `UF_NODUMP`.

Compare symbolic link text with `readlink`, including absolute links and links with missing targets. A preserved link can point outside the copy. Check the skip report for named pipes, Unix sockets, character devices, and block devices. Verify that no destination objects were created for those entries. Check deliberate exclusions separately.

Ordinary errors discard staging. A crash or forced termination can leave a private `.whisk-*` directory beside the target. Check that no transfer is using it before cleanup. If the process stopped during publication, inspect the target before retrying.

## Verify SSH push and pull

For [streaming Copy](engine.md#streaming-copy), select one new writable folder.
Check the one-row approval and persisted job ID. Verify private bytes before
the last directory is listed. Introduce a late conflict or cancel in flight:
the public folder must remain absent and an unrelated arrival must survive.
Test a missing temporary file before the listing, an unlink after staging,
one stable edit, an unstable edit, hard links across pages, a literal link,
and a pipe. Inspect a completed receipt on a fresh handle. An interrupted
reservation must remain uncertain and refuse all management actions.
Check its retained names and logical bytes independently, including nested
folders, a second name for one file, and a literal symlink. Force a directory
version change during its first streaming listing. One stable retry must
produce exactly the fresh inventory. Repeated changes must identify the
directory and prevent publication. A mode change must stop immediately.
Move a staged directory away during enumeration, restore it before validation,
and confirm its withdrawal and the surviving sibling on both SSH routes.
After activation, edit a nested file or add an outside hard link; neither
tree may land. Replace the local source parent while the private inventory
is being checked. Both ordinary and streaming Copy must leave the public
name absent and the active private tree intact. Relocate private storage
before cancellation and again while workers remove files. Move the tree,
preparation, or recovery root and check that later entries survive. Between
journal removals, move the preparation, replace a log, or introduce an
unexpected name. Require cleanup to stop and preserve the remaining evidence.
Exercise all seven journal failures on both Copy paths. Use `cargo test --locked --lib`,
`cargo test --locked --test approved_copy`, and the loopback suite below.
Run `worker_errors_join_every_started_thread` and
`comparison_error_does_not_leave_a_panicking_worker_unjoined`. Combine an
early I/O failure with a later worker panic and check that the first error
returns to the caller. Include failure to start another thread. A staging
failure must leave the public names absent; a failed postpublication reread
must never confirm completion.

Run `directory_reader_failure_cannot_escape_review` for the planner.
Dropping the planner's channels must wake pending readers before joining
them. A panicking reader must fail the review, and a concurrent caller
error must retain its original kind.

In `buffered_journal_prefix_ends_at_a_checked_record`, drop the pending
buffer without writing it and check every line on disk at eight capacities.
Truncate a stored line or change its checksum and require inspection to fail.
In `cancelled_inspection_releases_spilled_evidence_and_keeps_history`,
cancel both between calls and while the state lock is held. Verify that
only the 257 skipped rows remain and the last page is still accessible.
For late cancellation, run `cargo test --release --locked --test approved_copy streaming_cancel_after_many_private_files -- --ignored --nocapture`.
It checks 128, 256, 512, 1,024, 2,048, 8,192, and 32,768 files. Require
the exact private count before cancellation, an interrupted and
confirmed unpublished result, empty private and public destinations, and
every original file's contents. The ordinary suite also cancels a nested
tree with deferred hard links and a literal link. Cancel during collection
after two private names share an inode and at least 2,048 independent files
are private. Inject a failed worker hydration policy and require the queue
to stop accepting claims. Truncate the directory and literal link metadata
replies or interrupt at the final acknowledgment. Check that neither private
slot exists. On macOS, also cancel metadata installation after the setgid
probe on a directory that inherited a supplementary group. Replace one staged file
or give it an unexpected alias at both 256 and 2,048 private files.
Require both names and the intent to survive, with no clean-stop claim.

On macOS, run `cargo test --locked --lib scan::manifest` for the APFS
streaming checks. Exercise an extra hard link, a detached parent replaced
by a symlink, a missing file, an edit through an open descriptor, duplicate
and case-changed names, cancellation, and all file version fields. At the
4,097th eligible sibling, remove the first pending file and require the
individual fallback to reject the run. Use the [APFS reference](benchmarks.md#one-million-files-apfs-and-transport-references)
for timing. Check the complete Copy independently through the receipt.

Run `cargo test --locked --lib copy_review_is_inventory_only` to check
that the source helper rejects content and metadata digests during
ordinary and streaming Copy reviews. Update and Mirror must still accept
both digest rounds while the checked listing is open.
Run `cargo test --locked --lib copy_rejects_in_place_metadata_requests`
for the execution matrix. Require `DATA` with both verification settings,
`META` only for Update and Mirror, and `FULL` only for verified Update
and Mirror jobs.

Use `python3 -B scripts/check-remote-sync.py` for the reviewed engine. In both directions check unlink, append, truncation, single and repeated edits during transfer, and changes to queued and sealed files. Check the adjusted progress and receipt, subsequent payloads, sparse ranges after close, skipped special files, multiple-page metadata comparisons, and interrupted publication. A second job must report the interrupted ID. Verify that inspected evidence still matches at acknowledgment and that neither inspection nor acknowledgment republishes data. Only an active journal reports `pending`. Inspect archived interruptions and completed jobs separately.

Allow 600 seconds for the cold build before opening the loopback server.
Use Cargo's reported test executables directly with separate 150-second
timeouts. Confirm one recovery test, one linked-replacement test, and the
remote integration suite ran. For a timeout reproduction, substitute a
delayed test process and verify it has exited before the fixture closes.
Killing only the Cargo wrapper can leave the running test trying to
reconnect after its temporary host key and server have disappeared.

The `mixed_probe_rounds` fixture compares the same 64 files locally and in
both SSH directions with Quick Mode off. It checks each decision and the
bytes read per side. Sixteen head mismatches and 16 tiny matches leave 32
tail probes. One interior mismatch requires a complete reread from byte
zero. Require the same ordered page and totals on all three paths.

Run `cargo test --locked --lib sync::compare` for the 1,048,576-byte
concurrency boundary, deferral during a full read, and poisoned locks.
When an earlier worker returns an interruption and a later worker panics,
the caller must receive the interruption and join both workers. Run
`cargo test --locked --test compare large_local_pairs` on APFS to check
ordered decisions and read counts for 64 pairs of 1,048,577-byte files.
In this fixture the last byte is outside the head probe, and there is no
tail probe. An edit there requires a complete read. Equal content with
different permissions must still produce a metadata action.

Run `python3 -B scripts/check-ssh.py` after building the release binary. The [test server](../scripts/ssh_fixture.py) uses temporary host and client keys, a pinned host key, a high loopback port, and a forced command that confines helper installation and relative test paths to its temporary home. It requires no changes to the system SSH service.

The [integration suite](../scripts/check-ssh.py) checks installation in both directions, helper reuse, isolated pinned PairSync helpers, upgrades, alias resolution, host-key rejection, file and directory contents, links, metadata, unusual names, conflict handling, invalid members and fallback under a session limit. Rust protocol tests inject short reads, truncated channels and count mismatches. The [benchmark matrix](benchmarks.md#ssh-performance) covers compression, latency, channel counts and a bandwidth limit.

The same suite forces direct TLS on loopback and checks the selected transport. Rust tests reject a substituted certificate, an unexpected IP address, a mismatched session binding, and a complete archive missing TLS closure. Check `-v` for the transport and validate the network interface separately on hardware.

If a push loses its final acknowledgment, inspect the requested target before retrying. The remote receiver may already have published it. A pull waits for a clean remote exit before publishing locally.

## Check progress and Thunderbolt routing

Use the PairSync window script with its disposable bundle identifier.
A temporary home alone can share macOS preferences with the installed app.
Run the ordinary, `--large`, and `--stream` fixtures separately. Verify that
the installed preference domain, saved job locations, and development
bundle are unchanged. Record time to the first observed activity separately
from time to the streaming label, the first processed bytes, and the refreshed
destination listing. The Accessibility checks include sheet dismissal and
the time to query the window hierarchy.

After a release build, run `python3 -B scripts/check-json.py` for JSON output, special-file skip events, pinned file identities, missing control sockets, cancellation and conflicts on disposable fixtures.

With a trusted Mac connected by Thunderbolt and configured for SSH, run `python3 -B scripts/check-bridge.py HOSTNAME`. This sends and returns a 1.073741824 GB test file five times. It checks SHA-256 and interface counters independently, and tests the small file threshold and forced SSH. Temporary paths are removed on exit. The standalone test can install or replace a private remote helper. Use a test account that permits this.

For the reviewed engine, run the physical suite from each Mac. Record the
controller and launch environment separately from the transfer direction.
If opening the verified data route returns `EHOSTUNREACH` or `ENETUNREACH`,
require the system diagnostic, cable and Local Network guidance, and the
manual SSH setting. Check that cancellation and endpoint mismatches keep
their own errors. Never switch an approved job to a different route.

For a [warm 400 GB upload](benchmarks.md#sustained-400-gb-transfer-profile),
use `python3 -B scripts/measure-bridge.py HOSTNAME --engine --400gb-clone-push --stream`
with at least 500 GB free on the receiving Mac. The source shares APFS
blocks. Record the helper hash and the two times separately: transfer
through acknowledgment and exit, then the independent check. Both
`--engine` 400 GB fixtures check all file names, types, link counts,
sizes, modes, nanosecond modification times, and SHA-256 values. A new
name, unexpected alias, or metadata change must fail the check even if
every expected digest matches.

On macOS run `swift test --package-path macos -c release` to test the transfer model. Set `WHISK_TEST_PEER=HOSTNAME` for its additional push and pull test over the cable.

## Verify a compressed benchmark archive

Use only a trusted archive, work as an unprivileged user, and keep the original tree. Stop writers before capture and comparison. A live database can change during a walk, even when each individual read succeeds.

| Check | What it establishes |
| --- | --- |
| `zstd -t` | The compressed stream passes its integrity check. |
| `zstd -dc … \| tar -tf -` | The system tar reader can list entries. Inspect their paths. |
| Extract and compare | The restored files and links can be compared with an independent reference. |

### Compare the extracted directory

This zsh example assumes the archive contains one top-level directory named `photos`. Define `check_tree` above, then set `archive` and `src` to your paths. Choose a scratch volume outside the source with room for the expanded data. The example retains the restore.

```zsh
(
  set -euo pipefail
  archive=/path/to/backup.tar.zst
  src=/path/to/photos
  [[ -f "$archive" && -d "$src" ]] || exit 1
  zstd -t "$archive"
  zstd -dc "$archive" | tar -tf -
  scratch=$(mktemp -d "${TMPDIR:-/tmp}/whisk-restore.XXXXXXXX")
  echo "Review $scratch"
  mkdir "$scratch/out"
  zstd -dc "$archive" | tar -xpf - -C "$scratch/out"
  dst="$scratch/out/photos"
  entries=("$scratch/out"/*(DN))
  [[ $#entries == 1 && -d "$dst" && ! -L "$dst" ]] || exit 1
  check_tree "$src" "$dst"
)
```

Check permissions, timestamps, and ownership independently if they matter.

## Archive limits

`ptar` handles regular files, directories, symlinks, and regular-file hard links. It records modes, numeric IDs, and whole-second modification times. Use `--nanos` for fractional times. Restoring ownership may require privileges.

Extended attributes, Finder tags, resource forks, ACLs, and file flags are omitted. Sparse files expand. Non-UTF-8 archive member names or link targets cause errors. The standalone `ptar` example rejects special files. The Whisk CLI skips and reports them. The reader checks for common changes to open files but cannot provide a consistent filesystem snapshot.
