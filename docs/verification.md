# Verify transfers

## Reviewed folder jobs

For two quiescent local folders, run `./target/release/whisk verify LEFT RIGHT`. Success requires the same in-scope names, regular-file data (XXH3-128), literal symlink text, file and directory permissions, and modification times including symlinks. The containers themselves are outside the comparison. The check reads files from the filesystem; the OS can serve warm pages. There is no durable-media guarantee.

Use trusted, locally mounted filesystems. Stop writers and keep a separate backup. The engine requires precise timestamps, descriptor-relative lookup, locking, and atomic rename support. Type changes, unresolved hard links, privileged modes, and ambiguous names can block work. Special files are skipped; Mirror blocks deletions in a plan with skips. Exclusions protect both sides and prevent removal of enclosing folders. A retained parent can appear as an extra. An incomplete traversal, mount boundary, or detected cloud placeholder stops the job.

Folder jobs cover the regular data fork and the attributes above. They do not compare ownership, ACLs, extended attributes, resource forks, creation times, flags, or sparse layout. An APFS clone can inherit extra attributes; a streamed replacement can lose them. Keep data needing these attributes out of scope. For an independent check on disposable fixtures, compare file bytes with `cmp`, link text with `readlink`, and permissions and nanosecond modification times with `os.lstat` in Python.

### Interrupted publication

Stop in the app or press Ctrl-C in the terminal to request cancellation. Before publication, Whisk can discard positively identified, unchanged private slots. A stop during publication can leave some changes visible. A staging progress count alone does not confirm success.

If Whisk reports an unfinished `.whisk-transaction`, stop other writers and confirm no job is active. **Preserve the entire directory, including its journal.** Each numbered slot maps to a relative path in the journal. Compare the recorded `source`, `destination`, and `staged` device and inode numbers to `os.lstat` results. A slot can contain staged data, the previous destination, or an unexpected occupant. A `begin` without `done` has an uncertain outcome. Directory attributes are finalized separately, after child operations. `committed` indicates publication finished and cleanup may remain. A process crash can leave partial records; identities alone cannot establish content equality.

Inspect the live source, live destination, and corresponding slots independently. Keep any unique or uncertain contents in a separate safe location. After reconciliation, move the transaction outside both roots on the same volume. Compare again and review a fresh plan. Whisk neither automatically replays the journal nor offers Undo.

## Verify a local copy

Whisk checks the sender and receiver results, archive structure, entry count, and stream byte count. A successful exit can include skipped entries. A standalone special file or a batch consisting entirely of special files produces no destination. Confirm the final counts and inspect any reported skips. It does not include a separate content comparison or a durable media flush. Keep the source until you verify the copy.

For two directories, use checksum dry runs in both directions while the source is stable. Both commands must succeed with no itemized changes. Keep the trailing slashes and the `-n` dry-run option.

```sh
rsync -rlHnci photos/ backup/photos/
rsync -rlHnci backup/photos/ photos/
```

For a single file, use `cmp original copy`. Check metadata and hard-link groups separately. Whisk copies ordinary permission bits and modification times, including fractional seconds. It leaves ownership to the destination account and drops setuid, setgid, and sticky bits. The metadata and encoding limits below apply to local and remote copies.

Compare symbolic link text with `readlink`, including absolute links and links with missing targets. A preserved link can point outside the copy. Check the skip report for named pipes, Unix sockets, character devices, and block devices. Verify that no destination objects were created for those entries. Check deliberate exclusions separately.

Ordinary errors discard staging. A crash or forced termination can leave a private `.whisk-*` directory beside the target. Check that no transfer is using it before cleanup. If the process stopped during publication, inspect the target before retrying.

## Verify SSH push and pull

Run `python3 -B scripts/check-ssh.py` after building the release binary. The [test server](../scripts/ssh_fixture.py) uses temporary host and client keys, a pinned host key, a high loopback port, and a forced command that confines helper installation and relative test paths to its temporary home. It requires no changes to the system SSH service.

The [integration suite](../scripts/check-ssh.py) checks installation in both directions, helper reuse, isolated pinned PairSync helpers, upgrades, alias resolution, host-key rejection, file and directory contents, links, metadata, unusual names, conflict handling, invalid members and fallback under a session limit. Rust protocol tests inject short reads, truncated channels and count mismatches. The [benchmark matrix](benchmarks.md#ssh-performance) covers compression, latency, channel counts and a bandwidth limit.

The same suite forces direct TLS on loopback and checks the selected transport. Rust tests reject a substituted certificate, an unexpected IP address, a mismatched session binding, and a complete archive missing TLS closure. Check `-v` for the transport and validate the network interface separately on hardware.

If a push loses its final acknowledgment, inspect the requested target before retrying. The remote receiver may already have published it. A pull waits for a clean remote exit before publishing locally.

## Check progress and Thunderbolt routing

After a release build, run `python3 -B scripts/check-json.py` for JSON output, special-file skip events, pinned file identities, missing control sockets, cancellation and conflicts on disposable fixtures.

With a trusted Mac connected by Thunderbolt and configured for SSH, run `python3 -B scripts/check-bridge.py HOSTNAME`. This sends and returns a 1 GiB test file five times. It checks SHA-256 and interface counters independently, and tests the small file threshold and forced SSH. Temporary paths are removed on exit. The standalone test can install or replace a private remote helper. Use a test account that permits this.

On macOS run `swift test --package-path macos -c release` to test the transfer model. Set `WHISK_TEST_PEER=HOSTNAME` for its additional push and pull test over the cable.

## Verify a compressed benchmark archive

Use only a trusted archive, work as an unprivileged user, and keep the original tree. Stop writers before capture and comparison. A live database can change during a walk, even when each individual read succeeds.

| Check | What it establishes |
| --- | --- |
| `zstd -t` | The compressed stream passes its integrity check. |
| `zstd -dc … \| tar -tf -` | The system tar reader can list entries. Inspect their paths. |
| Extract and compare | The restored files and links can be compared with an independent reference. |

### Compare the extracted directory

This zsh example assumes the archive contains one top-level directory named `photos`. Set `archive` and `src` to your paths. Choose a scratch volume outside the source with room for the expanded data. The example retains the restore and both logs.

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
  rsync -rlHnci "$src/" "$dst/" > "$scratch/forward.log"
  rsync -rlHnci "$dst/" "$src/" > "$scratch/reverse.log"
  wc -l "$scratch/forward.log" "$scratch/reverse.log"
  [[ ! -s "$scratch/forward.log" && ! -s "$scratch/reverse.log" ]] || exit 1
  echo 'Both checksum dry runs found no itemized differences.'
)
```

Keep `-n` for both dry runs. The reverse pass detects extra entries. A successful exit status can still accompany itemized differences, so inspect the logs and any warnings. Check permissions, timestamps, ownership, and hard-link groups independently if they matter.

## Archive limits

`ptar` handles regular files, directories, symlinks, and regular-file hard links. It records modes, numeric IDs, and whole-second modification times. Use `--nanos` for fractional times. Restoring ownership may require privileges.

Extended attributes, Finder tags, resource forks, ACLs, and file flags are omitted. Sparse files expand. Non-UTF-8 archive member names or link targets cause errors. The standalone `ptar` example rejects special files. The Whisk CLI skips and reports them. The reader checks for common changes to open files but cannot provide a consistent filesystem snapshot.
