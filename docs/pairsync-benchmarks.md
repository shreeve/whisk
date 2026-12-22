# PairSync over Thunderbolt

These measurements describe the December 2026 builds. The reproduction instructions use the [current source build](app.md#build-from-source). Record both source revisions when comparing results.

## Whisk 0.4.0 native API

The packaged development client on two Apple silicon Macs used a connected SSH master. `Tests/NativeReview.swift` enables independent content rereads unless specified and reopens the receiver’s receipt. The timer includes those steps. The Whisk throughput fixture disables the optional reread and times independent SHA-256 separately.

With the packaged engine-9 helper, a 400 GB Thunderbolt push took **85.7886 s (4.663 GB/s)** from launch through acknowledgment. Independent SHA-256 passed in 147.604 s. All 200 files crossed the link. APFS clones shared the blocks of four 2 GB source files, favoring warm reads. This trial excludes a forced media flush and UI refresh.

The Whisk `--engine --mixed --connected-only --compare` fixture transferred a selected 4 GB directory with 20,000 files and 201 directories. Three-trial median Copy times were **3.916 s push and 3.921 s pull**. The independent inventory and SHA-256 checks passed on every transfer. Quick Mode read zero payload bytes and took 1.059 / 0.894 s. With Quick Mode off, comparison read 4,032,768,000 bytes per side including head probes and took 2.534 / 2.637 s. These measurements exclude SwiftUI.

### Selected folder publication

`BenchmarkTests.testLargePeerPlan` pushes a single selected folder. Each group contains 1,000 six-byte files; ten groups form a branch. The sample has two branches and the full test has 100. Each comparison walks the tree afresh. The edited comparison checks exactly two replacements and both parent metadata restorations. Controller memory is the maximum resident size observed during the three comparisons. The transfer timer excludes setup, subsequent comparisons, cleanup, and screen rendering.

| Build | Files | Verified Copy through inspection (s) | First / repeat / edited comparison (s) | Controller peak (MB) |
|---|---:|---:|---:|---:|
| Engine-7, per entry | 1,000,000 | 1,127.607 | 22.421 / 22.631 / 23.679 | 49.73 |
| Engine-8, per entry | 20,000 | 7.544 | 0.495 / 0.548 / 0.490 | — |
| Engine-8, per entry | 20,000 | 6.730 | 0.483 / 0.470 / 0.484 | — |
| Root rename prototype | 20,000 | 3.149 | 0.509 / 0.514 / 0.478 | 48.30 |
| Root rename prototype | 20,000 | 3.144 | 0.509 / 0.441 / 0.502 | 48.35 |
| Engine-9, sealed root, serial receiver | 1,000,000 | 262.973 | 23.818 / 24.036 / 23.630 | 49.69 |
| Engine-9, parallel staging and rereads, overlapping final checks | 20,000 | 2.020 | 0.486 / 0.551 / 0.542 | 48.09 |
| Same | 20,000 | 1.964 | 0.524 / 0.501 / 0.533 | 48.09 |
| Same | 20,000 | 1.977 | 0.475 / 0.477 / 0.524 | 48.22 |

With 10 ms controller sampling, the two per-entry samples spent about 4.445 and 3.925 seconds publishing. Both prototype samples spent about 0.015 seconds in that phase. Engine-9 records withdrawn slots before activation. Its million-file run finished review at 6.970 s, began staging at 21.432 s, publication at 172.812 s, and verification at 172.906 s. The verified receipt arrived at 256.147 s. Reopening the receipt took 6.826 s. All 1,001,101 entries and 6,000,000 logical bytes were accounted for. The test took 460.005 s including the fixture, three comparisons, and cleanup. Several optimizations separate the million-file builds. These runs include no preview cache.

On 20,000 files, four staging workers took 3.072 and 3.118 s through inspection. Parallel published-file rereads gave 2.855, 2.774, and 2.793 s. Overlapping final source checks with receiver reconciliation brought the median to **1.977 s**, including inspection. Receiver receipts arrived at 1.929, 1.863, and 1.875 s. With the app’s default verification setting (no extra content rereads), one trial reached the receipt at 1.665 s and inspection at 1.757 s. A separate check of every name, type, file link count, and byte passed in 0.345 s.

**One million files with default settings.** Review took 7.062 s. Staging began at 21.606 s, publication at 172.010 s, and final verification at 172.111 s. The receipt arrived at **187.192 s** and inspection finished at **193.771 s**. The independent receiver check passed in another 94.640 s. First, repeat, and edited comparisons took 23.361, 22.707, and 22.875 s. Controller peak reached 49.48 MB. The full fixture took 482.042 s. All 1,001,101 entries and 6,000,000 bytes were accounted for with zero skips.

**One million files with content rereads.** One trial reached the receipt at 198.614 s and inspection at 205.374 s. The separate receiver check passed in another 93.954 s. The controller slept during the next comparison and the connection failed. This trial supplies transfer measurements only.

The complete rerun reached the receipt at **221.979 s** and inspection at **228.949 s**. The independent receiver check passed in 89.213 s. First, repeat, and edited comparisons took 24.342, 26.435, and 26.697 s with zero, zero, and four changes. Controller peak reached 50.28 MB. On the edited review, reading every row took 1.404 s. The first page and indexed filters returned the same four changes in 0.491 ms. The full test took 527.020 s.

**Preview filters.** In three 20,000-file trials, the edited review had two replacements and two directory metadata updates. Scanning every Swift row took 28.238, 44.135, and 32.131 ms. Reading the first page and requesting the two actions from the same review took 0.476, 0.539, and 0.512 ms. Both methods returned exactly the expected paths. The filter ran second. Timings exclude discovery and display rendering.

**Workspace readiness.** `PAIRSYNC_WORKSPACE_PROFILE=1` exercises the real workspace on a 2,048-file loopback transfer. Each file contains 4,096 bytes. The timer starts at the Copy command and stops when the destination listing is ready. The test checks every file independently. A visible foreground frame requires separate measurement. Times are rounded independently.

| Run | Progress samples | First progress (ms) | Receipt (ms) | Refresh (ms) | Total (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 4 | 202 | 592 | 27 | 620 |
| 2 | 3 | 197 | 585 | 30 | 615 |
| 3 | 3 | 202 | 520 | 30 | 550 |
| 4 | 3 | 197 | 498 | 38 | 536 |
| Unified prompts, 1 | 3 | 183 | 517 | 38 | 554 |
| Unified prompts, 2 | 3 | 189 | 544 | 24 | 568 |

### Migration and directory tests

Engine-9 with four staging workers took 1.941, 1.922, and 1.883 s. Four additional workers during the published-file reread gave 1.866, 1.858, and 1.781 s. Overlapping the final source checks gave **1.637, 1.630, and 1.573 s**. The three first / repeat / edited comparisons took 389 / 407 / 421 ms, 384 / 393 / 446 ms, and 372 / 413 / 405 ms. Every edited review proposed the exact replacement and parent metadata restoration.

The root rename prototype completed migration in **2.146, 2.135, and 2.161 seconds**. First / repeat / edited comparisons took 424 / 400 / 406 ms, 430 / 429 / 416 ms, and 411 / 413 / 385 ms. The verified transfer includes one 1.073741824 GB archive and 10,000 small files.

With private engine-7, `BenchmarkTests.testMigration` copied 10,000 files and a 1.073741824 GB archive. Three trials took **5.815, 5.731, and 6.407 seconds**. First comparisons took 383, 306, and 316 ms. Repeats took 395, 307, and 347 ms. After an edit they took 378, 501, and 354 ms. Each edited review proposed exactly one replacement and restoration of the affected parent directory’s metadata. No cache flush separated the comparisons.

Two separate diagnostic series took 9.5558, 10.2463, and 5.7835 seconds, then 11.2513, 11.3072, and 11.2532 seconds. Comparisons took 0.35–0.46 seconds. Those runs failed a test expectation that omitted the directory restoration. They are excluded from the passing series.

With private engine-6, `WhiskDirectoryTests.testNewTree` took 1.2628 / 1.2707 seconds over direct TLS and 1.1310 / 1.2299 over SSH (push / pull, 2,048 files). The 268.435456 MB archive took 0.2879 / 0.2856 seconds for Copy and 0.2824 / 0.2688 seconds for preview. These are single observations.

## Historical transfer measurements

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

Each control included two selected folders, a symlink, and generated 4,096-byte files. Each cell is a single copy interval in seconds. We forced the Whisk path for the smaller two tests to measure setup cost.

| Files | Payload | Whisk push | rsync push | Whisk pull | rsync pull |
|---:|---:|---:|---:|---:|---:|
| 256 | 1.048576 MB | 0.738 | 0.184 | 0.419 | 0.213 |
| 1,024 | 4.194304 MB | 0.679 | 0.364 | 0.462 | 0.457 |
| 2,048 | 8.388608 MB | 0.746 | 0.546 | 0.564 | 0.811 |

The December 16 build used 2,000 files as an initial threshold for small-file batches. At 2,048 files, rsync won on push and Whisk won on pull. The crossover depends on the machines and the data. The large trials preceded final adjustments to eligibility, private folder cleanup, and error reporting. The 2,048-file control exercised those changes with the Whisk binary supplied to the test.

## Reproduce

The tables record historical builds. For a new measurement of the same workload, use a verified Thunderbolt connection to a second Mac, a working noninteractive SSH login, and the matching helper from a packaged development build. The native tree benchmark compares Whisk over SSH and the verified direct route. It checks reviewed bytes, published bytes, and receiver receipts. Timings include verification and receipt inspection. Allow space for the generated source and round-trip copies.

```sh
PAIRSYNC_TEST_PEER=other-mac.local \
PAIRSYNC_TEST_WHISK="$PWD/dist/PairSync.app/Contents/MacOS/whisk" \
PAIRSYNC_TREE_BENCH=1 swift test -c release --filter WhiskDirectoryTests.testNewTree
```

## Single archive over Thunderbolt

On December 17, 2026, the M5 Pro (rsync 3.5.2) initiated transfers with the M5 (rsync 3.5.1). Each trial used a fresh destination and the same synthetic 4.294967296 GB file. The first and last 65,536 bytes compress easily, like an archive header and padding. The rest is random. Each route ran three times per direction, rotating the order. Every trial required a verified transfer and an Undo record. Each round trip also compared the returned file byte for byte.

| Direction | Method | Copy | Verification and finish | Total | Copy GB/s |
|---|---|---:|---:|---:|---:|
| M5 → M5 Pro | Reviewed rsync | 8.493 s | 1.026 s | 9.775 s | 0.506 |
| M5 → M5 Pro | Reviewed Whisk | 1.629 s | 1.003 s | 2.912 s | 2.637 |
| M5 → M5 Pro | Copy with Whisk | 1.123 s | 1.112 s | 2.235 s | 3.824 |
| M5 Pro → M5 | Reviewed rsync | 8.738 s | 1.032 s | 10.239 s | 0.492 |
| M5 Pro → M5 | Reviewed Whisk | 2.965 s | 1.180 s | 4.465 s | 1.449 |
| M5 Pro → M5 | Copy with Whisk | 2.023 s | 1.258 s | 3.281 s | 2.123 |

Each column is an independent median. Rates use decimal GB. The reviewed methods time the same workflow with acceleration disabled or enabled. Their copy interval includes rechecking, transferring, and publishing. Total time also includes preview, preparation, and final verification. Direct Copy starts at the destination check and ends its copy interval when Whisk confirms private staging. Its remaining time includes checksum verification, publication, and Undo preparation. The SSH session was connected before timing began.

[Raw trials](pairsync-archive.csv) include a separate control that repeats a single random 1.048576 MB block. Its rsync rates differ substantially, so the table uses only the fresh random payload. In the CSV, pull means M5 → M5 Pro, push means M5 Pro → M5, and copy means the direct Copy workflow.

To measure the random archive workload with Whisk Copy and reviewed Sync, run on the initiating Mac with the same peer and Whisk variables above, substituting `PAIRSYNC_ARCHIVE_BENCH=1 swift test -c release --filter WhiskPeerTests.testArchiveOverThunderbolt` for the tree benchmark.

## Large-tree planning and completion

December 20, 2026. Release-optimized tests on two Apple silicon Macs over a verified Thunderbolt connection. All fixtures were temporary. No migration folders were read or changed by the benchmarks. The controlling Mac sent the files. Timers exclude SSH setup, fixture creation and removal.

### One million real files

One 0.15.0 development run, with 1,000,000 six-byte files in 1,101 directories. This measures filesystem operations with 6 MB of logical payload. It does not measure sustained bandwidth for large files. There was no million-file baseline run.

| Operation | Seconds | Result |
| --- | ---: | --- |
| Select missing root and stage with Whisk | 21.31 | 1,000,000 files, 6,000,000 bytes |
| Check the staged tree, publish and record Undo | 15.35 | 36.66 seconds total including staging |
| First full comparison | 57.56 | No differences |
| Repeat comparison | 0.247 | No differences |
| Repeat after changing a different file on each Mac | 1.057 | Both expected paths, no others |

Peak resident memory reported by the test process during these comparisons was 94.6 MB. That excludes the separate Whisk, rsync and helper processes, the other Mac and filesystem caches. A separate synthetic test of parsing, counting and collision checking one million unchanged rows took 2.63 seconds with a 109 MB test-process peak. A million **changed** rows requiring full review or Undo expansion can use considerably more memory.

### Receiver metadata on the same million-file workload

December 20, 2026. One push per build over the same verified Thunderbolt link. The times below include collecting metadata on the receiver. A separate full comparison returned no changes on each run. A subsequent edit on each Mac produced the two expected paths. No optional full content comparison was requested.

| Build | Through Whisk acknowledgment | Finish and record Undo | End to end |
| --- | ---: | ---: | ---: |
| 0.15.0 development baseline | 21.313 s | 15.345 s | 36.658 s |
| Initial native receipt prototype | 23.207 s | 6.924 s | 30.131 s |
| 0.15.1 development | 23.080 s | 6.473 s | 29.553 s |

The last run spent 58% less time finishing and 19% less time overall. The receiver allocated 32 bytes per entry for the receipt plus vector capacity, directories, links, and transfer buffers. The final metadata walk streamed the check and Undo digests. The 10,000-file plus 1.073741824 GB benchmark took a median 1.088 s over three runs versus 1.086 s on the baseline. This workload showed no material end-to-end difference. These are separate runs under ordinary machine load. File count, path lengths, caches, and disk activity affect timing.

### Before and after

Independent medians of three trials per revision. Each trial copied one new folder containing 10,000 small files and one 1.073741824 GB random file. The first preview follows the copy and the second repeats it. The third preview must find exactly one edited source file. The baseline uses the same test harness with production sources at `1355329`. The default trades the independent checksum reread for metadata and receipt checks. Enable **Verify contents after transfer** to request the extra content comparison.

| Operation | Baseline | 0.15.0 development |
| --- | ---: | ---: |
| Through Whisk staging | 659 ms | 684 ms |
| After staging | 1,327 ms | 403 ms |
| Total to Undo receipt | 1,986 ms | 1,086 ms |
| First comparison | 343 ms | 338 ms |
| Repeat comparison | 377 ms | 197 ms |
| One edited file | 447 ms | 419 ms |

The copy improvement came from less work after staging. The similar first-comparison and one-edit times illustrate the fixed cost of invoking helpers on a smaller tree. The small tree has 100 groups directly under the selected folder. The million-file tree has a second level of grouping, so the planner can exclude most siblings when two groups change.

### Listing versus comparing

On one Mac, 100 directories each held 1,000 empty files with identical modification times on both sides. One file changed size. Four alternating trials per method found the correct single change. Native recursive rsync (`-nrtii`) took a median 495 ms. Listing with fd 10.5.0 (`-HI0 --strip-cwd-prefix`) took 51 ms. Sorting those names, removing trailing directory slashes and giving the entire NUL-delimited list to rsync (`--no-recursive --dirs --relative --from0 --files-from=-`) brought the total to 2,712 ms including listing. Both rsync runs emitted all file rows. This tests a full list, not a sparse list of already approved changes. PairSync does not depend on fd.

### Repeat these measurements

Use the [physical test setup](../macos/HANDOFF.md#two-mac-whisk-check) with `PAIRSYNC_TEST_PEER` and `PAIRSYNC_TEST_WHISK` set. Run each test separately. The large fixture needs space for a million directory entries and allocated blocks on each volume. Allow several minutes for setup and cleanup.

```sh
PAIRSYNC_PROFILE=1 swift test -c release --filter PlannerTests.testMillionRows
PAIRSYNC_PROFILE=1 swift test -c release --filter BenchmarkTests.testMigration
PAIRSYNC_LARGE_PROFILE=1 swift test -c release --filter BenchmarkTests.testLargePeerPlan
```

For `testLargePeerPlan`, add `PAIRSYNC_SCALE_SAMPLE=1` for 20,000 files or leave it unset for one million. Add `PAIRSYNC_SCALE_DEFAULT=1` for the app’s default verification setting. The harness prints `verify`, times the receipt and subsequent inspection separately, and runs a separate receiver inventory and byte check before the three comparisons. Those comparisons start with a warm destination. The `cold` log label means the first comparison of the trial.

### Parallel staging check on a 381 GB tree

December 20, 2026. Two Apple silicon Macs connected over Thunderbolt. The receiving Mac initiated both direct Whisk pulls. Each run copied a new selection into an empty disposable destination with its own recovery store. Time starts in `QuickCopy.run` and ends after publication and recording Undo. Optional content verification was off.

| PairSync build | Through Whisk acknowledgment | Check, publish, and record Undo | End to end |
| --- | ---: | ---: | ---: |
| 0.15.1 | 176.13 s | 24.58 s | 200.71 s |
| 0.15.2 development | 189.43 s | 5.47 s | 194.90 s |

One run per build. Finalization took 78% less time. The second copy phase took 13.30 s longer, so the total fell by 5.81 s (2.9%). The test harness ran under different launch contexts because the background runner intermittently failed to establish the direct data connection. Both timed transfers used the verified bridge and completed without fallback.

To reproduce the workload, use 381 APFS clones of a 1,000,000,000-byte random file, followed by 300 directories with 1,000 subdirectories each. In each subdirectory, create one 12-byte file and ten empty files. Add one empty file when the zero-based subdirectory index is divisible by three. The result has 3,400,581 regular files, 300,301 directories including the selected root, and 381,003,600,000 logical bytes. Short names, cached source blocks, and empty files make this workload different from a live project tree.

On the second destination, the 0.15.1 checker took 23.98 s and the development checker took 5.79 s in separate read-only runs. Their complete receipts matched byte for byte, including the staging fingerprint, Undo fingerprint, entry and file counts, and unique and logical sizes. The same comparison on the first destination with an earlier parallel prototype also matched (5.81 s parallel, 24.37 s serial, parallel first). Those isolated runs exclude publication and the recovery record. A sample large file matched the source by SHA-256 on each run. The hardware regression suite exercises actual Undo and refuses edits after copying.

### Indexed checks on nested folders

December 20, 2026. Two Apple silicon Macs connected over Thunderbolt. Each run pulled a new synthetic selection with its own recovery store. Trials alternated between 0.15.2 and a 0.15.3 prototype from the same foreground SSH session type. The timer covers QuickCopy through publication and the Undo receipt. It excludes fixture creation and teardown. Optional content verification was off.

| Run | Through Whisk acknowledgment | Check, publish and record Undo | Total |
| --- | ---: | ---: | ---: |
| 0.15.2 A | 10.512 s | 2.529 s | 13.041 s |
| Indexed A | 9.724 s | 0.688 s | 10.412 s |
| 0.15.2 B | 10.179 s | 2.469 s | 12.649 s |
| Indexed B | 9.561 s | 0.696 s | 10.257 s |

For each of 1,000 projects, create ten subdirectories. In each subdirectory make a three-level chain with 12 files at each level. One file per level holds 12 bytes and the others are empty. Place a dangling symbolic link at the second level of every fifth chain. Include the selected folder and its private wrapper when counting all 403,002 entries. This workload stresses metadata with just 360,000 bytes of regular file contents. The prototype preceded the final memory bound on fallback listings.

An independent checker comparison on the receiving Mac scaled that pattern to 9,200 projects. The same 3,707,602 entries included 3,312,000 tiny regular files, 377,202 directories, and 18,400 dangling links. The serial checker ran first and last (50.88 s and 50.28 s). The indexed checker ran twice between them (10.85 s and 10.73 s). Peak resident memory rose from about 4.7 MB to 30.4 MB. Both versions agreed on the original tree digest, the Undo fingerprint, the counts, and both byte totals. The indexed checker’s outer seal also covers the directory schedule.

These four timings cover fresh metadata checks only. For this isolated test the harness built the schedule separately from the same directory names in byte-sorted depth-first order, prefixed by the old checker’s tree digest. Normal copies use Whisk’s own receive order and write-time digest. The test excludes building the schedule, copying, publication and recovery. It does not estimate the transfer time of a live 381 GB project tree.
