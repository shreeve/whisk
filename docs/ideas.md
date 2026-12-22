# Ideas, not plans

## Send only the changed parts of a large file

Whisk replaces a changed file whole. Between Macs on a fast link that is usually quicker than working out what changed. It could pay off for a large disk image, database, or log on a slow link.

**The idea:** an off-by-default mode in which two tiny reads decide whether a changed file is probably an edited version of the old one. Only then do the expensive work.

1. Consider a file only if its copy has another size or other contents, and only above a minimum size. The speed of the link sets that minimum: sending the whole file has to take longer than reading both copies. On a fast cable that may be never, and on a slow link perhaps 20 MB.
2. Compare the first 16 KB. If they differ, send the whole file.
3. Compare 16 KB at the 1 MB position. If they differ, send the whole file.
4. Compare checksums of fixed 1 MB blocks at the same positions and send only the blocks that differ. A file that only grew, such as a log, sends just its end.
5. Build the result in a clone of the old file, check it, then rename it into place. The old file stays complete until then.

**What the samples can get wrong.** Data inserted near the start shifts everything after it, so the 1 MB sample misses and the whole file is sent. Files that only share a header or a run of zeros can pass, which wastes a read of both copies. Neither can damage a file, because the samples choose a method and never decide that two files are equal.

**Fixed blocks before rsync's method.** Disk images and databases change in place and logs grow at the end, so fixed blocks cover both. rsync's rolling checksum also finds data that moved, but it needs far more work per byte. Add it only for a real case that needs it, and write it from the published algorithm: rsync's code is under the GPL.

Today, files of different sizes are never compared, because they already count as changed. When sizes match and contents are in doubt, Whisk checks the first 16 KB of a file of at least 1 MB, then reads the whole file once if that matches.
