# PairSync over Thunderbolt

These measurements describe the December 2026 builds. The reproduction instructions use the [current source build](../README.md#build-from-source). Record both source revisions when comparing results.

December 16, 2026. The controlling Mac used an Apple M5 and rsync 3.5.1. The peer used an Apple M5 Pro and rsync 3.5.2. PairSync copied one selected folder into a fresh destination on each trial. The folder contained 21,083 generated files of 329,316 random bytes each, grouped in 165 subfolders, plus an empty folder. The payload was **6,942,969,228 bytes**. No user project files were copied.

## Immediate copy of a missing folder

The same file count and payload on the same two Macs, using the direct path for a selected missing folder. This was one release-mode run per direction with generated random files, an empty folder, and a relative symlink. SSH was already connected. The timer starts before checking the destination names. The first progress event is a conservative upper bound on time to first data. The copy interval ends when Whisk confirms the transfer into private storage. Total time includes checksum verification, publication, and Undo preparation.

| Direction | First progress | Copy complete | Verified total |
|---|---:|---:|---:|
| Push | 0.320 s | 2.821 s | 11.000 s |
| Pull | 0.189 s | 6.662 s | 13.668 s |

Use the same peer and Whisk environment variables as below with `PAIRSYNC_QUICK_BENCH=1 swift test -c release --filter QuickCopyTests.testThunderboltSelection`. The reviewed path below measures a separate workflow.

## Reviewed transfer medians in seconds

| Direction | Engine | Preview and prepare | Copy | Verify | Total | Copy MB/s |
|---|---|---:|---:|---:|---:|---:|
| Push | Whisk | 1.03 | 4.07 | 12.97 | 17.81 | 1706.9 |
| Push | rsync | 1.06 | 23.47 | 9.82 | 34.35 | 295.8 |
| Pull | Whisk | 1.56 | 7.28 | 15.84 | 24.77 | 954.4 |
| Pull | rsync | 1.65 | 32.89 | 16.93 | 51.49 | 211.1 |

Medians are calculated independently. The copy interval includes revalidation, staging, publication, cleanup, and the remaining rsync work. The Whisk path includes an APFS clone on the sender and one encrypted data transfer. The rsync baseline uses PairSync’s reviewed manifest, compression, and SSH on the same cable. Both paths run PairSync’s final checksum verification and create an Undo record. Total time begins at preview and ends when verification finishes. SSH was already connected. Rates are decimal MB/s calculated over the copy interval.

The data resists compression. Results can change with file sizes, compressibility, cache warmth, and storage. No caches were flushed. This measures PairSync on new data. It does not measure incremental edits, bare rsync, or the peak speed of the cable.

## Trials in execution order

| Round | Engine | Direction | Preview and prepare | Copy | Verify | Total |
|---:|---|---|---:|---:|---:|---:|
| 1 | whisk | push | 1.013493 | 4.405892 | 16.029635 | 21.449019 |
| 1 | whisk | pull | 1.519967 | 7.275067 | 16.070626 | 24.865660 |
| 1 | rsync | push | 1.129578 | 23.616552 | 9.108482 | 33.854612 |
| 1 | rsync | pull | 1.666984 | 32.889174 | 16.929390 | 51.485548 |
| 2 | rsync | push | 1.062949 | 23.469511 | 9.815757 | 34.348217 |
| 2 | rsync | pull | 1.648520 | 32.548108 | 15.791943 | 49.988571 |
| 2 | whisk | push | 1.030573 | 4.067478 | 12.711713 | 17.809764 |
| 2 | whisk | pull | 1.637355 | 6.942736 | 15.838115 | 24.418206 |
| 3 | whisk | push | 1.028803 | 3.645506 | 12.967705 | 17.642013 |
| 3 | whisk | pull | 1.561661 | 7.480242 | 15.731135 | 24.773038 |
| 3 | rsync | push | 0.996586 | 22.644808 | 10.865418 | 34.506812 |
| 3 | rsync | pull | 1.495936 | 33.974467 | 21.637216 | 57.107619 |

## Small controls

Each control included two selected folders, a symlink, and generated 4 KiB files. Each cell is a single copy interval in seconds. We forced the Whisk path for the smaller two tests to measure setup cost.

| Files | Payload | Whisk push | rsync push | Whisk pull | rsync pull |
|---:|---:|---:|---:|---:|---:|
| 256 | 1 MiB | 0.738 | 0.184 | 0.419 | 0.213 |
| 1,024 | 4 MiB | 0.679 | 0.364 | 0.462 | 0.457 |
| 2,048 | 8 MiB | 0.746 | 0.546 | 0.564 | 0.811 |

PairSync uses 2,000 files as an initial threshold for small-file batches. At 2,048 files, rsync still won on push and Whisk won on pull. The crossover depends on the machines and the data. The large trials preceded final adjustments to eligibility, private folder cleanup, and error reporting. The 2,048-file control exercised those changes with the Whisk binary supplied to the test.

## Reproduce

Use a verified Thunderbolt connection to a second Mac, a working noninteractive SSH login, rsync 3 on both sides, and the CLI from a packaged development build. From the repository root, check `dist/PairSync.app/Contents/MacOS/whisk --whisk-protocol` for `WHISK-8`. Allow room for the generated source and all six round-trip copies. The tree benchmark retains about 49 GB locally and 42 GB remotely until teardown. The test uses disposable paths and checks the staged byte count, the number of Whisk copy launches, and verification for every trial.

```sh
PAIRSYNC_TEST_PEER=other-mac.local \
PAIRSYNC_TEST_WHISK="$PWD/dist/PairSync.app/Contents/MacOS/whisk" \
PAIRSYNC_TREE_BENCH=1 swift test -c release --filter WhiskDirectoryTests.testNewTree
```

## Single archive over Thunderbolt

On December 17, 2026, the M5 Pro (rsync 3.5.2) initiated transfers with the M5 (rsync 3.5.1). Each trial used a fresh destination and the same synthetic 4 GiB file (4,294,967,296 bytes). The first and last 64 KiB compress easily, like an archive header and padding. The rest is random. Each route ran three times per direction, rotating the order. Every trial required a verified transfer and an Undo record. Each round trip also compared the returned file byte for byte.

| Direction | Method | Copy | Verification and finish | Total | Copy GB/s |
|---|---|---:|---:|---:|---:|
| M5 → M5 Pro | Reviewed rsync | 8.493 s | 1.026 s | 9.775 s | 0.506 |
| M5 → M5 Pro | Reviewed Whisk | 1.629 s | 1.003 s | 2.912 s | 2.637 |
| M5 → M5 Pro | Copy with Whisk | 1.123 s | 1.112 s | 2.235 s | 3.824 |
| M5 Pro → M5 | Reviewed rsync | 8.738 s | 1.032 s | 10.239 s | 0.492 |
| M5 Pro → M5 | Reviewed Whisk | 2.965 s | 1.180 s | 4.465 s | 1.449 |
| M5 Pro → M5 | Copy with Whisk | 2.023 s | 1.258 s | 3.281 s | 2.123 |

Each column is an independent median. Rates use decimal GB. The reviewed methods time the same workflow with acceleration disabled or enabled. Their copy interval includes rechecking, transferring, and publishing. Total time also includes preview, preparation, and final verification. Direct Copy starts at the destination check and ends its copy interval when Whisk confirms private staging. Its remaining time includes checksum verification, publication, and Undo preparation. The SSH session was connected before timing began.

[Raw trials](whisk-archive.csv) include a separate control that repeats a single random 1 MiB block. Its rsync rates differ substantially, so the table uses only the fresh random payload. In the CSV, pull means M5 → M5 Pro, push means M5 Pro → M5, and copy means the direct Copy workflow.

To reproduce the random trials, run on the initiating Mac with the same peer and Whisk variables above, substituting `PAIRSYNC_ARCHIVE_BENCH=1 swift test -c release --filter WhiskPeerTests.testArchiveOverThunderbolt` for the tree benchmark.
