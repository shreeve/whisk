# Verify a local copy

Whisk checks the sender and receiver results, archive structure, entry count, and stream byte count. A successful exit can include skipped entries. A standalone special file or a batch consisting entirely of special files produces no destination. Confirm the final counts and inspect any reported skips. It does not include a separate content comparison or a durable media flush. Keep the source until you verify the copy.

The CLI lists each skipped path and type on stderr and includes the count in the normal summary. Quiet mode keeps individual warnings. JSON mode sends one `skipped` event per entry before `complete`. The [reviewed Rust writer](engine.md#reviewed-local-file-additions) also stores the list in its job outcome.

For reviewed Copy, check the adjusted entry and byte totals after any `missing source` or `changed source` skips. A disappearance detected before publication leaves the target name untouched. Whisk validates all reviewed children before publishing a single new folder, then checks the selected root immediately before rename. A child can disappear between those checks. Losing the source after a verified publication leaves the copy in place. Use `inspect_copy` with the saved job ID to check the result after a lost acknowledgment. Neither the source nor destination is frozen during a job.

For independent content checks in the Rust library, set `request.verify_content = true` before comparison. The writer compares staged bytes to the source and checks the published file against the digest from that read. For directories, verify the mode and modification time after the last child is installed. Check sparse extents on volumes that support hole reporting. Check that copied hard links share an inode on the destination and remain independent of the source. Unsupported metadata and unsafe alias changes block publication.

For two directories, use checksum dry runs in both directions while the source is stable. Both commands must succeed with no itemized changes. Keep the trailing slashes and the `-n` dry-run option.

```sh
rsync -rlHnci photos/ backup/photos/
rsync -rlHnci backup/photos/ photos/
```

For a single file, use `cmp original copy`. Check metadata and hard-link groups separately. Whisk copies ordinary permission bits and modification times, including fractional seconds. It leaves ownership to the destination account and drops setuid, setgid, and sticky bits. The metadata and encoding limits below apply to local and remote copies.

Compare symbolic link text with `readlink`, including absolute links and links with missing targets. A preserved link can point outside the copy. Check the skip report for named pipes, Unix sockets, character devices, and block devices. Verify that no destination objects were created for those entries. Check deliberate exclusions separately.

Ordinary errors discard staging. A crash or forced termination can leave a private `.whisk-*` directory beside the target. Check that no transfer is using it before cleanup. If the process stopped during publication, inspect the target before retrying.

## Verify SSH push and pull

Use `python3 -B scripts/check-remote-sync.py` for the reviewed engine. In both directions check unlink, append, truncation, single and repeated edits during transfer, and changes to queued and sealed files. Check the adjusted progress and receipt, subsequent payloads, sparse ranges after close, skipped special files, multiple-page metadata comparisons, and interrupted publication. A second job must report the interrupted ID. Verify that inspected evidence still matches at acknowledgment and that neither inspection nor acknowledgment republishes data. Only an active journal reports `pending`. Inspect archived interruptions and completed jobs separately.

Run `python3 -B scripts/check-ssh.py` after building the release binary. The [test server](../scripts/ssh_fixture.py) uses temporary host and client keys, a pinned host key, a high loopback port, and a forced command that confines helper installation and relative test paths to its temporary home. It requires no changes to the system SSH service.

The [integration suite](../scripts/check-ssh.py) checks installation in both directions, helper reuse, isolated pinned PairSync helpers, upgrades, alias resolution, host-key rejection, file and directory contents, links, metadata, unusual names, conflict handling, invalid members and fallback under a session limit. Rust protocol tests inject short reads, truncated channels and count mismatches. The [benchmark matrix](benchmarks.md#ssh-performance) covers compression, latency, channel counts and a bandwidth limit.

The same suite forces direct TLS on loopback and checks the selected transport. Rust tests reject a substituted certificate, an unexpected IP address, a mismatched session binding, and a complete archive missing TLS closure. Check `-v` for the transport and validate the network interface separately on hardware.

If a push loses its final acknowledgment, inspect the requested target before retrying. The remote receiver may already have published it. A pull waits for a clean remote exit before publishing locally.

## Check progress and Thunderbolt routing

After a release build, run `python3 -B scripts/check-json.py` for JSON output, special-file skip events, pinned file identities, missing control sockets, cancellation and conflicts on disposable fixtures.

With a trusted Mac connected by Thunderbolt and configured for SSH, run `python3 -B scripts/check-bridge.py HOSTNAME`. This sends and returns a 1.073741824 GB test file five times. It checks SHA-256 and interface counters independently, and tests the small file threshold and forced SSH. Temporary paths are removed on exit. The standalone test can install or replace a private remote helper. Use a test account that permits this.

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
