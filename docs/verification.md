# Verify a restore

Use only a trusted archive, work as an unprivileged user, and keep the original tree. Stop writers before capture and comparison. A live database can change during a walk, even when each individual read succeeds.

| Check | What it establishes |
| --- | --- |
| `zstd -t` | The compressed stream passes its integrity check. |
| `zstd -dc … \| tar -tf -` | The system tar reader can list entries. Inspect their paths. |
| Extract and compare | The restored files and links can be compared with an independent reference. |

## Compare a directory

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
