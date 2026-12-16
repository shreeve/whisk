# How Whisk moves data

## Parallel reads, ordered output

`ptar` walks directories depth first, sorting names by their bytes. The walker sends batches of 32 entries to workers in round-robin order. Each worker prepares ustar headers, adds pax records as needed, and reads file contents into eight reusable 1 MiB blocks. Workers read different files concurrently. A single large file flows through one worker.

The coordinator drains each batch in traversal order. It writes the first occurrence of a hard-linked file and points later entries back to it. This keeps links valid even when separate workers encounter the same inode. After all workers and the walker finish successfully, the coordinator writes one end marker.

Eight workers reserve 64 MiB for payloads, plus the output buffer, directory listings, queued paths, and hard-link map. A slow early batch can hold up later batches. Try a smaller `--batch` for uneven file sizes and compare the complete pipeline.

## Buffered writes

`ring` fills reusable blocks across short reads. A writer drains those blocks in order and returns them to the reader. The final block contains exactly the remaining bytes. Use `-b` for block size, `-m` for total buffer capacity, and `-p` for periodic statistics. The defaults are 1 MiB blocks and 128 MiB of buffering.

| Counter | What to investigate |
| --- | --- |
| Reader waited for space | All slots were occupied. Look at output speed. |
| Writer waited for data | The next block was unavailable. Look at traversal, reads, or compression. |
| Peak ready | The largest number of queued blocks. Compare it with the capacity before allocating more memory. |

Wait times include scheduling delays. A regular file accepts buffered writes by default. Use `--sync` to include a final `sync_all` on a regular output file and label that cost in any measurements.

## Planned copy command

The destination's trailing slash determines whether to append the source directory name. Preserve it before normalizing paths. Resolve relative paths under the remote account's home and let SSH interpret host aliases.

| Command | Result on the remote host |
| --- | --- |
| `whisk ./photos studio:incoming/` | `~/incoming/photos` contains the contents of `photos`. |
| `whisk ./photos studio:incoming` | `~/incoming` contains the contents of `photos` directly. |

The first remote implementation should work with an ordinary SSH login. Use normal host-key checks, select a compatible per-user helper, and pass paths as structured data. Start with one encrypted SSH stream. Measure any direct transport against that baseline and require peer authentication.

Extract into a fresh sibling directory. Reject paths and links that escape it. Stop on conflicts, propagate errors from every stage, and require the receiver to confirm successful extraction before publishing the result. Measure elapsed time through that acknowledgment and report independent verification separately.

For receiver experiments, hold the archive fixed and compare 1, 2, 4, and 8 writers. Resolve hard links in order and apply directory metadata after writing the children. Include large files, small files, mixed trees, interrupted peers, and full destinations in the tests.
