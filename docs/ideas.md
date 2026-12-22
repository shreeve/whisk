# Ideas, not plans

## Send only the changed parts of a large file

Whisk replaces a changed file whole. Between Macs on a fast link that is usually quicker than working out what changed. It could pay off for a large disk image, database, or log on a slow link.

**The idea:** a few tiny reads decide whether a changed file is probably an edited version of the old one. Only then do the expensive work.

1. Consider only large files that already exist on both sides, on a slow link.
2. Compare 16 KB at the start, at the 1 MB position, and at the end of the older, shorter copy. These need no full checksum first.
3. If the start or the 1 MB sample differs, send the whole file.
4. If both match, compare checksums of fixed 1 MB blocks at the same positions and send only the blocks that differ. If the shorter file also matches at its end, try it first as a file that only grew.
5. Build the result in a clone of the old file, check it, then rename it into place. The old file stays complete until then.

**What the samples can get wrong.** Data inserted near the start shifts everything after it, so the 1 MB sample misses and the whole file is sent. Files that only share a header or a run of zeros can pass, which wastes a read of both copies. Neither can damage a file, because the samples choose a method and never decide that two files are equal.

**Fixed blocks before rsync's method.** Disk images and databases change in place and logs grow at the end, so fixed blocks cover both. rsync's rolling checksum also finds data that moved, but it needs far more work per byte. Add it only for a real case that needs it, and write it from the published algorithm: rsync's code is under the GPL.

The current comparison already samples 16 KB at the start of files of at least 1 MB, and at the end from 16 MB, when it compares contents of equal-sized files.
