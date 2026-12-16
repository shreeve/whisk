# Verify a local copy

Whisk checks the sender and receiver results, archive structure, entry count, and stream byte count. A successful exit means the staged copy was published. It does not include a separate content comparison or a durable media flush. Keep the source until you verify the copy.

For two directories, use checksum dry runs in both directions while the source is stable. Both commands must succeed with no itemized changes. Keep the trailing slashes and the `-n` dry-run option.

```sh
rsync -rlHnci photos/ backup/photos/
rsync -rlHnci backup/photos/ photos/
```

For a single file, use `cmp original copy`. Check metadata and hard-link groups separately. Whisk copies ordinary permission bits and modification times, including fractional seconds. It leaves ownership to the destination account and drops setuid, setgid, and sticky bits. The archive limits below also apply to local copies.

Whisk rejects absolute link targets and relative symlinks that climb outside the tree. Parent components must precede ordinary path components in a link target. A link like `../photo` in a subdirectory is allowed. A link like `sub/../photo` is rejected because an intermediate link could change the meaning of `..`.

Ordinary errors discard staging. A crash or forced termination can leave a private `.whisk-*` directory beside the target. Check that no transfer is using it before cleanup. If the process stopped during publication, inspect the target before retrying.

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

Extended attributes, Finder tags, resource forks, ACLs, and file flags are omitted. Sparse files expand. Special files and non-UTF-8 paths or link targets cause errors. The reader checks for common changes to open files but cannot provide a consistent filesystem snapshot.
