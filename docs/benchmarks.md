# Benchmarks

1 GB is 1,000,000,000 bytes and 1 MB is 1,000,000 bytes. For fixtures and buffers shown to three decimal places in GB, the exact size is the nearest multiple of 1,073,741,824 bytes. Timings are specific to the machine, fixture, cache state, and build.

## Whisk 0.4 development library: local comparison

On one M5 Mac, the [equal-tree fixture](../tests/compare.rs) compared two local APFS directories with 10,000 pairs of identical 4,096-byte files and matching nanosecond mtimes. Timings cover `Request::compare` through the completed review, including listing both directories, joining names, allocating rows, and stopping the worker. These are warm-cache comparisons. There is no transfer, UI, disk flush, or remote acknowledgment. Other build checks ran concurrently.

| Development build | Quick Mode | File data read per side | Five trials (ms) | Median |
|---|---|---:|---|---:|
| In-memory rows | On | 0 MB | 16.83, 26.19, 12.38, 11.98, 12.56 | 12.56 ms |
| In-memory rows | Off | 40.96 MB | 404.49, 424.76, 325.47, 280.75, 277.89 | 325.47 ms |
| Version evidence and spill | On | 0 MB | 14.85, 11.75, 13.48, 12.50, 13.33 | 13.33 ms |
| Version evidence and spill | Off | 40.96 MB | 279.99, 277.60, 278.76, 278.54, 279.25 | 278.76 ms |
| Sorted vectors and reused scan buffers | On | 0 MB | 14.11, 11.09, 11.69, 12.09, 11.83 | 11.83 ms |
| Sorted vectors and reused scan buffers | Off | 40.96 MB | 283.82, 280.84, 280.41, 282.71, 280.65 | 280.84 ms |
| Aligned scan buffer | On | 0 MB | 12.69, 10.14, 11.22, 9.80, 11.18 | 11.18 ms |
| Aligned scan buffer | Off | 40.96 MB | 280.89, 279.30, 278.17, 280.03, 278.50 | 279.30 ms |
| Scanner with bounded prefetch | On | 0 MB | 11.70, 9.29, 10.62, 9.46, 10.05 | 10.05 ms |
| Scanner with bounded prefetch | Off | 40.96 MB | 272.28, 299.37, 320.15, 270.20, 270.84 | 272.28 ms |
| Extended metadata, serial | On | 0 MB | 435.95, 401.49, 401.05, 401.82, 420.02 | 401.82 ms |
| Extended metadata, serial | Off | 40.96 MB | 580.12, 424.11, 423.53, 424.22, 423.27 | 424.11 ms |
| Extended metadata, four workers | On | 0 MB | 146.04, 147.63, 135.98, 136.05, 136.62 | 136.62 ms |
| Extended metadata, four workers | Off | 40.96 MB | 170.82, 182.69, 154.32, 140.83, 141.10 | 154.32 ms |

Run `cargo test --release --locked --test compare measure_equal_tree -- --ignored --nocapture`. The fixture warms both modes once, alternates which goes first, and checks every row and the read totals outside the timed region. Quick Mode assumes a size and timestamp match and can miss same-size edits with restored timestamps. The full mode compares every byte on this fixture. These timings do not predict a 400 GB sync.

The builds ran separately. The spread in the first run makes a speedup claim unreliable. Spill configurations include scratch writes in the comparison time. File data read excludes metadata and scratch I/O. This single-directory fixture never starts the extra prefetch threads.

The scanner-only measurements exclude descriptor checks for extended attributes and ACLs. The extended metadata fixture ran under a macOS host that assigns provenance to new files. Those files do not qualify for the packed no-attribute shortcut. The four-worker build also excludes OS-managed provenance from the portable metadata set. In the serial metadata build, 16,384 empty pairs took 716.48 ms in one folder, 1,219.84 ms in 256 folders, and 819.87 ms in 2,048 folders. The accented-name case took 723.96 ms, and the source-only case took 69.53 ms.

**Review storage only.** One release run of `cargo test --release --locked --lib measure_million_rows -- --ignored --nocapture` built one million synthetic destination-only directory records in 82.08 ms and read and checked them in 78.54 ms. Scratch data occupied 93.89 MB. The block index and deletion bitmap reserved 0.229 MB combined. This excludes live directory listings, selection sets, temporary buffers, and process overhead. No million-file tree was traversed.

### Recursive listing and review

One M5 Mac, local APFS, December 20, 2026. Each side held 16,384 empty regular files spread over one level of subdirectories. The fixture uses lowercase ASCII names and matching file timestamps. Each time covers discovery, joins, classification, spill, and worker shutdown. Every review was checked outside the timer. Run `cargo test --release --locked --test compare measure_discovery -- --ignored --nocapture` for one warm-up and seven timed comparisons per shape.

| Directories × files per directory, per side | Ordered maps | Sorted vectors, lowercase ASCII shortcut | Plus direct child open and reusable attribute buffer |
|---|---:|---:|---:|
| 1 × 16,384 | 19.39 ms | 17.19 ms | 17.44 ms |
| 256 × 64 | 27.67 ms | 27.06 ms | 24.44 ms |
| 2,048 × 8 | 112.55 ms | 94.10 ms | 68.80 ms |

Medians from separate runs. The 2,048-directory baseline ranged from 105.77 to 283.33 ms, versus 68.62 to 69.58 ms for the reusable buffer run. The largest reduction came on the tree with the most directories. The fixtures do not measure cold storage, deep paths, or file payloads.

**Follow-up runs.** Each cell is a seven-run median in ms. The Unicode case uses `Résumé-` and a five-digit ordinal. The source-only case compares 2,048 populated directories to an empty destination and checks every proposed addition. An unusually slow wide-directory run is included.

| Scanner | 1 × 16,384 | 256 × 64 | 2,048 × 8 | Unicode, 1 × 16,384 | Source only |
|---|---:|---:|---:|---:|---:|
| Fold both listings | 36.22 | 24.19 | 70.10 | 28.15 | — |
| Fold each distinct spelling once | 17.55 | 24.53 | 69.40 | 23.78 | — |
| Same with source-only fixture | 17.33 | 24.83 | 69.46 | 23.15 | 55.90 |
| Inline one-sided scans, aligned buffers, and stricter mount checks | 17.36 | 24.26 | 70.18 | 24.80 | 52.79 |
| Same, separate repeat | 17.47 | 24.22 | 69.36 | 23.95 | 39.72 |
| Prefetch one paired directory | 17.34 | 16.54 | 56.75 | 21.91 | 36.40 |
| Prefetch restricted to APFS | 15.73 | 16.30 | 56.35 | 22.14 | 35.63 |

The last repeat ran with `cargo test --release --locked --test compare measure_ -- --ignored --nocapture --test-threads=1`. The first inline run overlapped other checks. In a separate APFS correctness fixture, `cargo test --locked --lib measure_packed_regular_files -- --nocapture` returned complete packed metadata for 1,024 of 1,024 regular files. Every stamp matched a separate no-follow lookup. See the [Rust walker review](engine.md#rust-walker-review).

**Listing threads in isolation.** `cargo test --release --locked --lib measure_listing_workers -- --ignored --nocapture` assigns known independent directories on one local APFS volume to threads in round-robin order. It includes thread startup and shutdown, listing, sorting, and entry checks. It excludes parent discovery, scheduling queues, joins, and review storage. Medians of six runs after a warm-up, rotating which thread count goes first:

| Directories × files | One thread | Two threads | Four threads |
|---|---:|---:|---:|
| 256 × 64 | 10.06 ms | 6.96 ms | 4.14 ms |
| 2,048 × 8 | 29.08 ms | 20.23 ms | 13.12 ms |

In the full review, prefetch activates for the two paired multi-directory cases. With 256 directories the median fell from 24.22 to 16.30 ms; with 2,048 directories it fell from 69.36 to 56.35 ms. The source-only and single-directory cases measure run-to-run variation with this change. The eight-pending-directory threshold limits thread startup on small jobs; its crossover remains unmeasured.

## Whisk 0.4 development library: reviewed recursive Copy

One M5 Mac, same-volume APFS. The [fixture](../tests/approved_copy.rs) copies 32 directories, 2,048 regular files of 4,096 bytes each (8.388608 MB total), and 32 symbolic links. Time starts at comparison and includes review creation, approval, private staging, publication, verification, and the committed receipt. The fixture independently reopens the receipt, checks each file and link, and removes the destination outside the timer. It alternates verification order and drops one warm-up per setting. The five timed samples per setting are sorted. These are local clone-eligible files.

| Build | Content verification | Trials (ms) | Median |
|---|---|---|---:|
| Serial staging | Off | 842.88, 852.49, 855.15, 864.43, 868.38 | 855.15 ms |
| Serial staging | On | 1049.07, 1056.54, 1062.97, 1075.51, 1085.26 | 1062.97 ms |
| Four staging workers | Off | 667.02, 685.47, 686.27, 687.22, 698.89 | 686.27 ms |
| Four staging workers | On | 786.29, 788.38, 789.29, 791.48, 804.32 | 789.29 ms |
| Four workers, Darwin `O_NOFOLLOW_ANY` root checks | Off | 556.83, 560.04, 561.55, 567.43, 581.75 | 561.55 ms |
| Four workers, Darwin `O_NOFOLLOW_ANY` root checks | On | 651.60, 657.96, 658.46, 664.74, 675.07 | 658.46 ms |
| Repeat with live-edit handling | Off | 557.75, 559.50, 562.63, 568.97, 584.10 | 562.63 ms |
| Repeat with live-edit handling | On | 650.92, 655.16, 658.70, 664.86, 665.72 | 658.70 ms |
| Engine-8 control | Off | 523.02, 526.94, 537.44, 537.53, 542.49 | 537.44 ms |
| Engine-8 control | On | 581.41, 584.32, 584.50, 590.00, 596.16 | 584.50 ms |
| Pinned parent chain | Off | 438.89, 439.39, 440.45, 442.65, 442.83 | 440.45 ms |
| Pinned parent chain | On | 480.04, 493.42, 497.94, 504.21, 515.98 | 497.94 ms |
| Pins and directory `fsync` | Off | 319.41, 320.34, 320.58, 321.11, 322.14 | 320.58 ms |
| Pins and directory `fsync` | On | 371.19, 373.56, 373.98, 377.29, 387.95 | 373.98 ms |

The last two series retained the current parent chain and checked each component by name without following links. A separate three-second sample of a remote million-file copy during directory finalization spent 607 of 658 receiver samples in `fcntl` under `tree::finalize`. It describes that phase alone. On local APFS, creating 64 directories, setting time and permissions, and issuing `F_FULLFSYNC` per directory took 256.98 ms versus 4.47 ms with `fsync` (five alternating samples after warm-up). Whisk uses `fsync` for each finalized directory and retains `sync_all` for the same-volume installed journal and commit.

In the sparse control, 16 files with a 41.94304 MB leading gap took 64.90 versus 2.02 ms for the same two policies. All 192 files retained the first data offset after close. APFS filled 1.048576 MB gaps with either policy. The writer checks the actual allocated ranges after `fsync` and refuses an altered layout.

Reproduce with `cargo test --release --locked --test approved_copy measure_recursive_copy -- --ignored --nocapture`. The measurements exclude UI time and transport. The difference between settings includes the overhead of independent staged and published content checks.

## Whisk 0.4 reviewed engine: physical Thunderbolt

Two Apple silicon Macs, December 20, 2026. The [engine fixture](../tests/bridge_engine.rs) requests an encrypted bridge connection, compares two directories, checks every proposed addition, approves the exact review, executes it, and checks the destination receipt. The outer timer includes process startup through exit. Review time starts inside the process and includes SSH setup, route negotiation, discovery, review, and approval. The [driver](../scripts/measure-bridge.py) checks the bridge counters and independently hashes every received file. All the checks below passed.

**400 GB:** One connected push of 200 files took **97.6818 s (4.095 GB/s)** including 176.8 ms through approval. Remote SHA-256 took 148.979 s, for 246.661 s combined. The [CLI fixture](#sustained-400-gb-push) describes how APFS clones shared the source blocks. All 400,000,000,000 bytes traversed the bridge. This run includes private staging, metadata, journal checks, publication, and acknowledgment. It excludes UI refresh, forced media flush, and the optional internal content reread. The source and destination were removed after verification.

| Session and direction | Four-file rates, 6.442 GB (GB/s) | Median | Review (ms) | SHA-256 (s) |
|---|---|---:|---|---|
| Fresh push | 3.525, 3.693, 3.776 | 3.693 GB/s | 249.1, 257.0, 243.0 | 2.414, 2.411, 2.404 |
| Fresh pull | 3.693, 3.700, 3.733 | 3.700 GB/s | 273.1, 267.1, 275.1 | 2.135, 2.127, 2.126 |
| Connected push | 3.997, 4.047, 4.071 | 4.047 GB/s | 135.5, 138.2, 131.9 | 2.375, 2.372, 2.370 |
| Connected pull | 3.650, 4.044, 4.021 | 4.021 GB/s | 132.6, 137.0, 133.5 | 2.140, 2.128, 2.126 |

**Buffer reuse and dense writes.** A separate connected baseline measured 3.130, 4.094, and 4.125 GB/s pushing and 3.367, 4.134, and 4.155 GB/s pulling. With per-connection buffer reuse and dense files growing as writes arrived, the same four-file test measured:

| Direction | Three trials (GB/s) | Median | Review (ms) | SHA-256 (s) |
|---|---|---:|---|---|
| Push | 3.662, 3.686, 3.435 | 3.662 GB/s | 160.8, 119.2, 147.1 | 2.359, 2.357, 2.351 |
| Pull | 2.923, 2.681, 2.565 | 2.681 GB/s | 106.2, 125.9, 107.6 | 2.819, 2.593, 2.503 |

The repeat **400 GB** push took **95.6554 s (4.182 GB/s)** including 160.8 ms through approval. Independent SHA-256 took 148.145 s, for 243.8004 s combined. Both sustained runs used the same clone-backed fixture design. The shorter trials slowed in both directions, and local verification also slowed. Separate runs cannot isolate the effect of buffer allocation, file sizing, and concurrent machine load.

**Packaged engine-9, 400 GB.** The same clone-backed design took **85.7886 s (4.663 GB/s)** through acknowledgment. Approval took 181.4 ms. The controller observed staging at 0.1844 s, publication at 85.5770 s, and verification at 85.6216 s. Independent SHA-256 passed in 147.604 s, or **233.3926 s** combined. This single push measures warm source reads. The local volume lacked space for a 400 GB pull or 400 GB of unique source blocks.

**Small files:** 2,048 × 4,096 bytes (8.389 MB) took 917.9, 715.1, and 884.7 ms to push, and 772.5, 1,107.9, and 821.8 ms to pull over a connected session. The median rates were 2,315 and 2,492 files/s. The first single trial before pipelining took 1,145.1 and 1,029.7 ms. The corresponding four-file trial with eight receive slots took 2.0621 and 2.3205 s, including 516.4 and 106.9 ms through approval. Setup times vary with installation and machine load.

**Private engine-5.** With the checked data descriptor reused for attributes, live progress, and bounded comparison windows, four-file pushes measured 3.635, 3.993, and 3.999 GB/s and pulls measured 2.910, 3.982, and 4.071 GB/s. The medians recovered to 3.993 and 3.982 GB/s. The same build took 1,006.8, 695.6, and 686.2 ms to push the small files, and 789.4, 966.7, and 765.2 ms to pull them.

For the following runs the driver also opened a new reviewed session on the retained SSH master after every SHA-256 check. It compared the 2,048 identical pairs, checked every decision, and asserted zero data bytes read with Quick Mode or 8.389 MB per side with Quick Mode off. Comparison time includes session setup through review availability. The buffered build batches small control writes, buffers SSH reads, and omits a second metadata capture when no change or resource fork is present.

| Build and direction | Copy (ms) | Quick comparison (ms) | Full comparison (ms) |
|---|---|---|---|
| Baseline push | 975.4, 751.6, 749.9 | 161.45, 152.12, 150.50 | 163.72, 174.83, 174.89 |
| Baseline pull | 770.0, 784.4, 775.0 | 184.46, 215.45, 200.36 | 159.01, 159.10, 163.82 |
| Buffered push | 917.8, 665.5, 685.2 | 139.78, 146.93, 146.17 | 158.77, 142.25, 170.52 |
| Buffered pull | 760.4, 788.3, 742.1 | 185.34, 177.37, 140.45 | 142.79, 149.70, 134.25 |

**Private engine-6.** Each 8,192-file run compared the unchanged tree five times per mode in alternating order. Values below are medians in milliseconds, including reviewed session setup on a connected SSH master. Four workers per endpoint handled independent small-file digest and attribute reads. Transfer times are single observations in seconds. The comparison results improved in all four cells. Separate runs under variable load do not establish a transfer improvement.

| Workers per endpoint | Push Quick / full (ms) | Pull Quick / full (ms) | Copy push / pull (s) |
|---|---:|---:|---:|
| 1 | 241.313 / 364.820 | 231.572 / 327.963 | 2.4628 / 2.9025 |
| 4 | 231.950 / 308.001 | 164.031 / 224.627 | 2.8416 / 3.3287 |

The 2,048-file runs under load took 1.5966, 1.2615, and 0.7260 s pushing and 0.7888, 1.5715, and 2.4416 s pulling. With engine-7 and concurrent verification jobs, 6.442 GB pushes reached 3.274, 4.042, and 4.060 GB/s, and pulls reached 2.106, 2.756, and 3.893 GB/s. All independent SHA-256 checks passed.

**Private engine-8.** Connected observations in execution order. A separate SHA-256 pass checked the received files in each direction. On 2,048 files the controller observed approximately 144–150 ms of staging and 423–431 ms of publication pushing, 447–449 ms of publication pulling. The sampler ran every 2 ms and can miss short phases. The 8,192-file log filter omitted comparison times.

| Direction | 6.442 GB (GB/s) | 2,048 files (ms) | Quick / full medians (ms) | 8,192 files (s) |
|---|---|---|---|---|
| Push | 3.595, 3.987, 4.011 | median 729.3 | 136.114 / 144.397 | 2.9284, 2.6197, 2.2913 |
| Pull | 2.928, 3.839, 3.887 | median 759.9 | 189.905 / 132.134 | 2.5279, 2.5742, 3.4259 |

**Private engine-9, per-entry publication.** Receiver workers alone gave connected 6.442 GB rates of 3.570, 3.991, and 3.986 GB/s pushing and 2.966, 3.476, and 3.529 GB/s pulling. Copy medians were 695.3 / 694.2 ms for 2,048 files and 2.4298 / 2.4669 s for 8,192 files. With parallel published-file rereads and overlapping final version checks available, the dense control reached 3.625, 4.019, and 4.050 GB/s pushing and 2.920, 3.774, and 3.848 GB/s pulling. The four-file control bypasses the small-file workers and the version prefetch. Variation on dense pulls remains unexplained.

Each small file contained 4,096 bytes. These controls leave optional content rereads off. SHA-256 passed independently. Copy and sampled phase durations are three-trial medians; Quick and full comparisons are medians of nine alternating observations each. All times are in milliseconds.

| Direction | Files | Copy | Staging | Publication | Quick | Full |
|---|---:|---:|---:|---:|---:|---:|
| Push | 2,048 | 686.6 | 102.298 | 421.840 | 129.365 | 145.680 |
| Pull | 2,048 | 695.8 | 103.095 | 430.335 | 104.179 | 119.548 |
| Push | 8,192 | 2,357.1 | 411.441 | 1,718.006 | 226.305 | 304.879 |
| Pull | 8,192 | 2,375.7 | 404.815 | 1,721.585 | 159.982 | 218.936 |

**Single selected directory.** PairSync’s packaged `BenchmarkTests.testLargePeerPlan` pushes a disposable tree over a verified bridge. Each file contains six bytes. Independent content rereads are enabled unless marked off. The controller samples phase transitions every 10 ms. Times in seconds from review start include the received receipt and a separate inspection; setup, cleanup, subsequent comparisons, and display are outside the timer. A dash means the phase was not sampled.

| Build | Files | Review | Staging starts | Publication starts | Verification starts | Receipt | Inspected |
|---|---:|---:|---:|---:|---:|---:|---:|
| Engine-7, per entry | 1,000,000 | — | — | — | — | — | 1,127.607 |
| Engine-8, per entry | 20,000 | 0.209 | 0.359 | 2.049 | 6.494 | 7.400 | 7.544 |
| Engine-8, per entry | 20,000 | 0.205 | 0.336 | 1.996 | 5.921 | 6.606 | 6.730 |
| Root rename prototype | 20,000 | 0.195 | 0.331 | 2.065 | 2.080 | 3.036 | 3.149 |
| Root rename prototype | 20,000 | 0.191 | 0.325 | 2.073 | 2.088 | 3.028 | 3.144 |
| Engine-9, sealed root, serial receiver | 1,000,000 | 6.970 | 21.432 | 172.812 | 172.906 | 256.147 | 262.973 |
| Engine-9, staging and reread workers | 20,000 | 0.200 | 0.353 | 1.678 | 1.693 | 2.703 | 2.855 |
| Same | 20,000 | 0.200 | 0.346 | 1.604 | 1.618 | 2.623 | 2.774 |
| Same | 20,000 | 0.204 | 0.352 | — | 1.598 | 2.642 | 2.793 |
| Plus overlapping final source checks | 20,000 | 0.212 | 0.348 | 1.671 | 1.686 | 1.929 | 2.020 |
| Same | 20,000 | 0.199 | 0.354 | — | 1.615 | 1.863 | 1.964 |
| Same | 20,000 | 0.207 | 0.357 | 1.618 | 1.633 | 1.875 | 1.977 |
| Same, optional rereads off | 20,000 | 0.206 | 0.365 | — | 1.536 | 1.665 | 1.757 |
| Same, optional rereads off | 1,000,000 | 7.062 | 21.606 | 172.010 | 172.111 | 187.192 | 193.771 |
| Same, rereads on, later comparison interrupted | 1,000,000 | 7.016 | 20.453 | 172.880 | 172.983 | 198.614 | 205.374 |
| Same, rereads on, complete run | 1,000,000 | 7.321 | 24.650 | 195.634 | 195.746 | 221.979 | 228.949 |

The prototype used a private tree in place of individually numbered slots. Engine-9 also journals withdrawn names before activation. The million-file builds differ in parent handling, directory flushes, and metadata calls as well as publication. The engine-9 run published 1,001,101 entries and 6,000,000 bytes. Its 151.38 s staging interval includes the complete prepublication check. Final verification through acknowledgment took 83.24 s. Subsequent fresh comparisons took 23.818, 24.036, and 23.630 s, with zero, zero, and four changes. Maximum controller memory observed was 49.69 MB. The receiver’s memory was not sampled.

With only four staging workers the two 20,000-file observations were 3.072 and 3.118 s. With four reread workers as well, overlapping final checks cut the median from 2.793 to 1.977 s (29.2%). A migration fixture of 10,000 small files and one 1.073741824 GB archive fell from 1.858 to 1.630 s (12.3%). These are screening results from successive builds. They do not establish the speedup on other machines or workloads.

With optional rereads off, the million-file run spent 150.405 s staging and validating before publication, 15.082 s verifying through acknowledgment, and 6.578 s reopening the receipt. A separate inventory, type, file link count, and byte check passed in 94.640 s. Fresh comparisons took 23.361, 22.707, and 22.875 s with zero, zero, and four changes. Controller peak was 49.48 MB. This test took 482.042 s including setup, checks, comparisons, and teardown.

With rereads enabled, the separate receiver check passed in 93.954 s after inspection. The controller slept during the subsequent comparison and the connection failed. Only the completed Copy and receiver check are recorded for this trial.

The complete rerun with rereads enabled passed the independent receiver check in 89.213 s. Fresh comparisons took 24.342, 26.435, and 26.697 s with zero, zero, and four changes. The controller peaked at 50.28 MB. The full test took 527.020 s. On the edited review, Swift paged every row in 1.404 s. The first page and indexed filters returned the same four changes in 0.491 ms.

**Review filtering.** Three 20,000-file runs with the action index took 1.952, 1.973, and 1.939 s through verified Copy and inspection. On the subsequent edited reviews, paging all rows through Swift found two replacements and two directory updates in 28.238, 44.135, and 32.131 ms. Fetching the first page plus both action filters took 0.476, 0.539, and 0.512 ms and returned the same paths. Filtering followed the full scan on the same review. These timings exclude comparison and rendering.

**PairSync workspace.** Two release-mode loopback SSH trials copied 2,048 selected files of 4,096 bytes each. The controller observed first progress at 183 and 189 ms, receipts at 517 and 544 ms, and complete destination listings at 554 and 568 ms from the Copy command. Independent byte checks passed outside the timer. These measurements exclude foreground rendering and physical network latency.

**macOS file flags.** Four paired release runs alternated build order on ordinary local files. Each number is the median of four process medians, each with five measured trials after warmup. The control handled local document tracking. The candidate also handled transparent compression, reused the writer’s descriptor metadata, and allowed tracking alone in the packed comparison shortcut.

| Local workload | Control (ms) | Candidate (ms) | Elapsed change |
| --- | ---: | ---: | ---: |
| Copy 2,112 entries, rereads off | 299.681 | 300.250 | +0.19% |
| Copy 2,112 entries, rereads on | 342.199 | 342.743 | +0.16% |
| Compare 10,000 equal files, Quick Mode on | 155.361 | 155.201 | −0.10% |
| Compare 10,000 equal files, Quick Mode off | 157.701 | 162.222 | +2.87% |

`measure_recursive_copy` times review through local execution, with independent inspection and content checks outside the timer. `measure_equal_tree` times review creation. Run each with `cargo test --locked --release --test approved_copy measure_recursive_copy -- --ignored --nocapture` or `cargo test --locked --release --test compare measure_equal_tree -- --ignored --nocapture`. The ranges overlap for all four controls. These measurements do not establish a speedup or measure the cost of decompressing a file.

**Wide directory.** `cargo test --locked --release --test compare measure_wide_directory -- --ignored --nocapture` creates 131,073 files in one source directory. The destination has five unequal lengths and one extra. A single in-memory run took 158.28 ms at a process peak of 26.48 MB. Sorting runs of 32,768 entries into anonymous scratch storage took 167.94 ms at 13.39 MB. Both measurements time review creation only. The fixture then checks every decision, a two-name selection, and a folded alias outside that selection. These single runs measure the memory tradeoff.

Repeat the physical tests with `python3 -B scripts/measure-bridge.py "$peer" --engine`. Use `--small --compare --connected-only --small-count 8192 --comparisons 5` or `--400gb-push` for the other workloads. The sustained fixture needs at least 500 GB free on the receiver. The optional UI and media durability measurements need separate instrumentation.

Use `--mixed --connected-only --compare` for one selected 4 GB folder with 200 directories of 100 files each. Each tenth file contains 1,963,136 bytes; the other 18,000 contain 4,096 bytes each. Bytes come from SHAKE256 of the UTF-8 string `whisk-mixed-1:` followed by the zero-based decimal file ordinal. Each direction checks exact review paths, route, interface counters, publication, receiver inventory, and per-file SHA-256. The comparison control requires zero data reads in Quick Mode and 4,032,768,000 bytes per side with it off, including the 2,000 head probes.

**Mixed results, engine-9.** Three connected trials per direction, in seconds. Copy runs from launch through acknowledgment with optional rereads off. The staging interval includes prepublication checks. Each phase and comparison column reports its own median. Independent receiver checks passed on all six transfers and warmed the destination before comparison.

| Direction | Copy trials | Median GB/s | Staging interval | Quick | Full | Independent check |
|---|---|---:|---:|---:|---:|---:|
| Push | 3.9162, 3.8330, 3.9656 | 1.021 | 2.594 | 1.059 | 2.534 | 1.845 |
| Pull | 4.2235, 3.7966, 3.9210 | 1.020 | 2.742 | 0.894 | 2.637 | 1.867 |

**Separate scheduling experiment.** A disposable build let workers install small files in mixed batches while the ordered reader streamed each large file. Push trials took 2.7463, 2.6817, and 2.6226 s. Pulls took 3.3787, 2.4294, and 3.1651 s. All independent checks passed. Median staging intervals were 2.160 and 2.567 s. Quick comparisons, which bypass this code, also sped up to 0.634 and 0.499 s. Since the controls moved substantially between series, the production scheduler still requires an entirely small batch. Alternate builds under the same load before attributing a gain to mixed scheduling.

### Local folder placement with one hard-linked pair

On December 21, 2026, a disposable PairSync release-mode test used Whisk `d111b3e` on a single local APFS volume with cloning available. Each Copy selected one new folder containing 128 directories of 128 files each, 4,096 bytes per file (16,513 entries, 67.109 MB of logical data). The two middle runs replaced the second file with a hard link to the first. All four used fresh destinations, isolated recovery, and the default verification setting. Times in seconds start at Copy, include comparison, and end at receipt in the workspace. The 125 ms UI snapshots give approximate phase boundaries. The first active byte rate and item rate were each rendered once offscreen during the series.

| Source | First staging sample | First placement sample | First verification sample | Receipt |
| --- | ---: | ---: | ---: | ---: |
| Independent files | 0.178 | 0.952 | — | 1.063 |
| One linked pair | 0.154 | 0.928 | 2.325 | 2.425 |
| One linked pair | 0.154 | 0.913 | 2.334 | 2.409 |
| Independent files | 0.153 | 1.056 | — | 1.180 |

One hard-linked pair selected per-entry placement for the entire tree. Independent files permitted a single root rename. A dash means verification finished between UI samples. After timing, each destination passed independent checks of every file's contents and the pair's inode relationship. These observations isolate a local scheduling cost; they do not measure external SSD throughput.

**Engine-10, December 21, 2026.** Four alternating release-build pairs used the same dimensions on local APFS. The linked case shared the first file of directory 0 with the last file of directory 127. The control had independent files throughout. Each trial used the Rust library, a fresh destination and recovery store, and default verification. Time starts before comparison and ends at the receiver receipt. Receipt inspection, byte comparisons of all 16,384 files, inode checks, and cleanup followed the timer. All checks passed. The app and external storage were outside this measurement.

| Selection | Engine-9 seconds | Engine-10 seconds | Median elapsed change |
| --- | --- | --- | ---: |
| One linked pair | 2.322, 2.358, 2.314, 2.341 | 1.021, 0.980, 0.970, 0.961 | −58.2% |
| Independent files | 0.996, 0.999, 1.007, 0.984 | 0.970, 0.985, 0.967, 0.963 | −2.9% |

The linked case fell from 2.332 to 0.975 seconds. The [publication regression](../src/sync/apply.rs) also checks that the first visible folder contains the entire selected group across batch boundaries.

**Separate APFS volume, engine-10.** One release-library run copied a new selection to a disposable APFS image mounted with ownership disabled. The 129,474 entries were one root, 1,000 directories, and 128,473 regular file names of 4,096 bytes each (526.225 MB logical). One pair spanned directories, and one other file had a name outside the selection. Review took 0.136 s and the receipt arrived at 38.820 s from review start with optional rereads off. Subsequent inspection, independent checks of every payload and link relationship, and two repeat comparisons passed. Quick Mode read zero data bytes for comparison; the full comparison read 526,225,408 bytes per side. Both returned only Skip. This checks behavior at that entry count. The image shares the host’s physical storage and cannot predict USB drive timings.

## Whisk 0.4 development CLI: physical Thunderbolt check

Two Apple silicon Macs, December 20, 2026. The [bridge check](../scripts/check-bridge.py) ran with identical 0.4.0 CLI and helper builds and an isolated helper home. The local disk reported 99% capacity in use, with about 17 GB available. Each 1.074 GB file repeated one random 1.048576 MB block. Times include login, TLS, publication, acknowledgment, and exit. The harness checked the route, bridge byte counters, and independent SHA-256 results outside the timer. It also passed small and forced SSH transfers, automatic route selection, and occupied-name checks.

| Operation | Five trials (GB/s) | Median |
|---|---|---:|
| Push | 2.368, 2.306, 2.357, 2.351, 2.371 | 2.357 GB/s |
| Pull | 0.679, 0.819, 0.820, 1.006, 1.038 | 0.820 GB/s |

The same CLI check with 51 GB free locally passed all five round trips. Median pull throughput rose to 2.279 GB/s. Free space and the time of the run changed together, so these trials cannot isolate storage pressure from background activity or cache effects.

| Direction | Five trials (GB/s) | Median |
|---|---|---:|
| Push | 2.364, 2.303, 2.484, 2.432, 2.414 | 2.414 GB/s |
| Pull | 2.279, 2.391, 2.255, 1.826, 2.355 | 2.279 GB/s |

In a separate low-space series, the 0.4.0 standalone helper served one verified remote file. We removed the local input and alternated which operation ran first in each pair. Local writes used 1,024 sequential writes of the same random 1.048576 MB block, from memory to a fresh file, through close. Pulls used a fresh CLI login and a new destination. Each file passed SHA-256 verification and was removed before the next trial.

| Operation | Five trials (GB/s) | Median |
|---|---|---:|
| Local write | 0.851, 1.331, 1.196, 1.708, 3.485 | 1.331 GB/s |
| Pull | 0.872, 0.906, 1.022, 1.059, 1.642 | 1.022 GB/s |

Both rates varied materially. Repeat with ample free space and a longer payload before tuning the receiver. These buffered CLI trials exclude forced disk flushes, PairSync review, and the development library’s journal.

### Four-file repeat with 6.442 GB

The [larger fixture](../scripts/measure-bridge.py) alternated fresh SSH logins and a retained authenticated connection. Each invocation sent four files with separate repeated random blocks. Every trial verified the negotiated Thunderbolt route, interface counters, and SHA-256 for each returned file. Rates include launch through acknowledgment and process exit. The time to the route event includes startup, negotiation, and any helper setup. Independent verification is timed separately. Medians include the first trial.

| Session and direction | Three trials (GB/s) | Median | Time to route (ms) | Verification (s) |
|---|---|---:|---|---|
| Fresh push | 3.548, 4.035, 4.039 | 4.035 GB/s | 440, 221, 220 | 2.430, 2.322, 2.321 |
| Fresh pull | 3.144, 3.953, 3.995 | 3.953 GB/s | 233, 234, 229 | 2.095, 2.069, 2.056 |
| Connected push | 3.451, 4.336, 4.321 | 4.321 GB/s | 485, 111, 116 | 2.287, 2.283, 2.282 |
| Connected pull | 4.366, 4.273, 4.349 | 4.349 GB/s | 94, 110, 97 | 2.052, 2.051, 2.057 |

Reproduce with `python3 -B scripts/measure-bridge.py "$peer"` using an approved peer. The 1.074 GB fresh-login medians measure shorter jobs. A setup cost of 230 ms takes nearly half of a 470 ms transfer.

### Sustained 400 GB push

One connected, encrypted development CLI push on December 20, 2026 transferred **400,000,000,000 bytes in 87.1845 seconds (4.588 GB/s)** through process exit and receiver acknowledgment. The route event arrived after 132.9 ms. The interface byte count covered the payload. Reading every remote file for independent SHA-256 verification took another 149.463 seconds. Total transfer plus verification: 236.65 seconds. The generated source and destination fixtures were removed.

Reproduce with `python3 -B scripts/measure-bridge.py "$peer" --400gb-push` on a trusted peer with at least 500 GB free. Each of four 2 GB files repeated its own random 1.048576 MB block. APFS clones produced 200 distinct file identities from those four inputs. The transfer sent the entire logical payload without compression. Shared source blocks favor warm reads. This single trial measures sustained transport and buffered destination writes. It excludes a forced media flush, reading 400 GB of unique source blocks, the reverse direction, engine comparison, and UI work.

## Direct TLS versus SSH over Thunderbolt

Two Apple silicon Macs connected by Thunderbolt Bridge copied the same **1.074 GB random file**. The table shows medians of five complete CLI runs per direction and transport, using decimal GB/s. The baseline is the phase 5 release build from `737561f`. The phase 6 release build selected direct TLS automatically. Both modes used one SSH login and AES-128-GCM encryption.

| Direction | SSH only | SSH control + direct TLS 1.3 | Speedup |
| --- | ---: | ---: | ---: |
| Push | 1.49 GB/s (720 ms) | **2.58 GB/s (416 ms)** | 1.73× |
| Pull | 1.44 GB/s (747 ms) | **2.23 GB/s (481 ms)** | 1.55× |

[All 20 trials](direct-trials.csv) passed SHA-256 verification. Direct pushes ranged from 2.41 to 2.62 GB/s and pulls from 1.70 to 2.44 GB/s. The runs measure buffered file copies on this pair of Macs. They include login, handshakes, copying, publication and exit. They exclude initial helper installation, checksum verification and durable flushing.

To repeat, target the peer's link-local IPv4 address on the bridge. Check the route and interface byte counters. Use a separate disposable home for each build's helper, warm both installations and alternate which executable runs first each round. Push the fixture to a fresh target, compare SHA-256 remotely, pull it to another fresh target and compare locally. Time each invocation separately and check `-v` for the actual transport. Bridge counters can count outgoing traffic twice, so rates use file bytes. To compare both paths using just the current build, set `WHISK_TRANSPORT=ssh` or `WHISK_TRANSPORT=direct`.

## SSH performance

### Thunderbolt Bridge between two Macs

Two Apple silicon Macs connected by a Thunderbolt cable copied random files over SSH. Each cell is the median of three runs in MB/s. The 1.074 GB runs used the existing SSH configuration, which negotiated AES-128-GCM without compression. Whisk selected one channel automatically. For the separate 536.870912 MB comparisons the test selected the cipher and compared one channel with four.

| File size | Cipher | Channels | Push MB/s | Pull MB/s |
| --- | --- | ---: | ---: | ---: |
| 1.074 GB | AES-128-GCM | 1 (auto) | 1442.9 | 1179.6 |
| 536.870912 MB | AES-128-GCM | 1 | 1084.6 | 979.6 |
| 536.870912 MB | AES-128-GCM | 4 | 779.4 | 699.6 |
| 536.870912 MB | ChaCha20-Poly1305 | 1 | 443.9 | 429.2 |
| 536.870912 MB | ChaCha20-Poly1305 | 4 | 432.5 | 411.8 |

The test explicitly bound SSH to the Thunderbolt Bridge, used the peer's link-local IPv4 address with its existing host key, and checked the route and interface counters. That earlier build required manual interface selection. The [30 hardware trials](thunderbolt-trials.csv) record the counter deltas as evidence of traffic on the bridge. Rates use file bytes divided by elapsed time, since interface counters can include duplicate accounting and unrelated traffic.

For each pair, push to a fresh temporary path on the peer, verify SHA-256 there, pull to a new local path and verify SHA-256 again. All 30 copies matched. Timing includes a fresh login through CLI exit with a previously installed temporary helper. It excludes initial provisioning and checksum verification. Reads may come from cache and publication does not force a durable flush. These are application transfer rates for these machines and files.

### Loopback test environment

These are loopback tests on one Apple silicon Mac with OpenSSH 10.5p1. All rates below are median **MB/s of file content** from three complete transfers. The timer includes a fresh SSH login, helper reuse, setup, transfer, publication and process exit. Every Whisk result passed an independent byte comparison outside the timer. The operating system could cache files. There was no durable flush.

### Latency and encryption

One 268.435456 MB file of random bytes, SSH compression off. The default test configuration negotiated ChaCha20-Poly1305. AES rows used AES-128-GCM in the disposable SSH config. Whisk leaves cipher selection to OpenSSH.

| Added round trip | Transfer | Channels | Push MB/s | Pull MB/s |
| --- | --- | ---: | ---: | ---: |
| None | Raw SSH | 1 | 486.8 | 475.9 |
| None | Whisk | 1 | 393.5 | 391.9 |
| None | Whisk | 4 | 404.8 | 405.3 |
| None | Whisk | 8 | 376.1 | 376.2 |
| None | Whisk with AES | 1 | 1295.0 | 1091.3 |
| 20 ms | Raw SSH | 1 | 73.4 | 74.5 |
| 20 ms | Whisk | 1 | 73.8 | 73.7 |
| 20 ms | Whisk | 4 | 211.0 | 214.4 |
| 20 ms | Whisk | 8 | 233.4 | 267.1 |
| 20 ms | Whisk with AES | 4 | 204.3 | 215.2 |
| 20 ms | Whisk with AES | 8 | 269.6 | 314.1 |

At 20 ms, removing file I/O and Whisk's framing from a single channel changed little. Four channels delivered about 2.9 times the throughput in both directions. Eight helped further at the cost of more processes and sessions. At low latency, cipher choice had the largest impact. The 67.108864 MB tests below show why using extra channels on every copy can waste time.

Raw SSH sent a 268.435456 MB stream of zeros from memory to a remote byte counter on push and from a remote zero source to the null device on pull. Each direction used the same SSH server and host-key verification as Whisk. The latency model delayed TCP data in each direction by 10 ms in a user-space proxy, which adds scheduling and copying overhead of its own. These measurements do not establish the speed of a physical network, Thunderbolt cable or external disk.

### SSH compression

Each pair below shows the rate with SSH compression **off → on**. The fast-link inputs were 67.108864 MB of synthetic access logs and about 67.1 MB of gzip-compressed random data. The last test used 16.777216 MB of logs with a simulated 12.5 MB/s limit and 20 ms added round trip. Compression can make the original file rate exceed the wire rate.

| Fixture | Channels | Push MB/s | Pull MB/s |
| --- | ---: | ---: | ---: |
| Loopback text | 1 | 328.8 → 188.0 | 304.1 → 190.5 |
| Loopback gzip | 1 | 341.7 → 66.0 | 340.3 → 65.9 |
| 20 ms text | 4 | 102.0 → 88.5 | 108.2 → 97.8 |
| 20 ms gzip | 4 | 99.8 → 47.7 | 115.2 → 50.3 |
| 12.5 MB/s text | 4 (auto) | 9.4 → 28.5 | 9.8 → 32.8 |

The single-channel loopback gzip push spent 0.14 client CPU seconds without compression and 0.98 with it. The limited text push took 1.79 seconds without compression and 0.59 with it, while client CPU time rose from 0.07 to 0.11 seconds. Enable compression per host when the workload benefits. The [trial data](ssh-trials.csv) includes both directions, wall time and CPU seconds for the client processes only. Server CPU and proxy work are excluded from that CPU counter.

### Reproduction

Run as an ordinary user with Python 3, OpenSSH client and server tools, and about 1.1 GB of temporary space. The server binds to loopback with temporary keys and a disposable home. The three benchmark commands print CSV, each with its own header.

```sh
cargo build --release --locked --bin whisk
python3 -B scripts/check-ssh.py
python3 -B scripts/bench-ssh.py
python3 -B scripts/bench-ssh.py --limited
python3 -B scripts/bench-ssh.py --speed
```

## Receiver performance

### Complete CLI copies

We compared the release executable at `de39644` with the parallel receiver on Apple silicon and APFS. Each pair used the same source, a new target, an empty executable search path, and quiet output. Timings include process startup through successful exit. The order alternated after a warm-up pair. Each value is the median of four timed copies. The last column measures independent verification of the parallel copy.

| Workload | Serial CLI | Parallel CLI | Speedup | Verification |
| --- | ---: | ---: | ---: | ---: |
| 8,192 small files plus links | 642.8 ms | 340.8 ms | 1.89× | 340.5 ms |
| Small tree plus 268.435456 MB | 696.2 ms | 395.5 ms | 1.76× | 426.2 ms |
| One 268.435456 MB file | 75.0 ms | 74.9 ms | 1.00× | 260.6 ms |

Each CLI result passed a recursive byte comparison and link checks or a single-file `cmp`. These are short, buffered, same-filesystem copies. Cache state was uncontrolled. The single-file results show no meaningful change. No trial includes an explicit durable flush.

### Isolating the receiver

Run the [benchmark](../src/receiver/bench.rs) with disposable storage and room for the input tree, an in-memory archive, and a fresh output tree. The command runs 180 trials including warm-ups.

```sh
cargo test --locked --release --lib receiver_matrix -- --ignored --nocapture
```

For each fixture the encoder produces a single in-memory tar/PAX archive. The receiver reads identical bytes on every replay. Timing includes staging, writes, metadata, links, and publication. The full-copy mode also runs the parallel sender and the 16.777216 MB ring. It calls the library directly, excluding CLI startup. Each row reports medians in milliseconds from four measured rounds after one warm-up, alternating ascending and descending order.

| Workload | Mode | 1 writer | 2 writers | 4 writers | 8 writers |
| --- | --- | ---: | ---: | ---: | ---: |
| 8,192 small files plus links | Replay | 475.9 | 313.3 | 218.8 | 251.0 |
| 8,192 small files plus links | Full copy | 511.9 | 354.9 | 271.2 | 301.0 |
| Small tree plus 268.435456 MB | Replay | 506.7 | 339.6 | 253.1 | 279.8 |
| Small tree plus 268.435456 MB | Full copy | 595.4 | 421.3 | 366.6 | 361.7 |
| One 268.435456 MB file | Replay | 29.6 | 28.0 | 27.0 | 29.1 |
| One 268.435456 MB file | Full copy | 37.0 | 38.4 | 37.8 | 37.8 |

The writer limit counts the decoder. Four writers won both small-file tests and the mixed replay. Eight saved very little on the full mixed copy, so Whisk uses four. A single large file bypasses the queues at every setting. The differences in that row reflect run-to-run variation.

### Buffer capacity

The same benchmark compares complete copies with four writers and 1.048576 MB ring blocks. Timings are in milliseconds.

| Workload | 2.097152 MB | 4.194304 MB | 16.777216 MB | 33.554432 MB |
| --- | ---: | ---: | ---: | ---: |
| 8,192 small files plus links | 275.3 | 279.3 | 290.4 | 296.1 |
| Small tree plus 268.435456 MB | 330.4 | 358.0 | 339.2 | 330.4 |
| One 268.435456 MB file | 38.0 | 37.4 | 36.2 | 37.7 |

The smallest ring did well on the trees. The 16.777216 MB ring had the lowest median for a single large file. Whisk retains 16.777216 MB for burst capacity. The extra memory at 33.554432 MB showed no consistent benefit.

The [raw trials](receiver-trials.csv) include the serial baseline, the initial parallel experiment, the final tuning sweep, and the separate CLI comparison. Round zero is warm-up. In the tuning sweep, `receive` and `copy` vary the writer limit. `ring` varies the capacity. After each run the benchmark compares file bytes, directory contents, modification times, modes, symlink targets, and hard-link identity. The last column records this time separately.

## Local integration check

On Apple silicon running macOS, compare the original binaries from commit `6c0b7e9` with the shared Rust implementation. Both historical builds used `cargo build --release --locked --bins`. To build the current examples, use `cargo build --release --locked --examples` and look in `target/release/examples/`. Warm up each command once, then run ten trials per binary, alternating the order of each pair. These are wall-clock medians including process startup, with output sent to the null device. Lower times are better.

| Workload | Original | Shared implementation | Change |
| --- | ---: | ---: | ---: |
| `ptar -j 8`, small files | 73.38 ms | 71.11 ms | −3.1% |
| `ptar -j 8`, mixed tree | 78.41 ms | 78.99 ms | +0.7% |
| `ring -b 1m -m 16m`, 268.435456 MB file | 20.55 ms | 20.98 ms | +2.1% |

The ranges of the paired runs overlap for all three workloads. These short tests show similar performance on this fixture. Longer trials on representative disks are needed to resolve differences of a few percent. A separate comparison of the two mixed-tree tar outputs found identical bytes.

To recreate the workload, make a disposable `tree/small` with 64 numbered directories. In each directory, write 128 numbered files of 1,024 plus the zero-based file index in bytes. The mixed tree adds a 268.435456 MB file, one hard link to the first small file, and a relative symlink to another small file. Use a repeating sequence of bytes from 0 to 255. Run both builds on the same unchanged fixture.

Three local `whisk` copies of the mixed tree (8,261 entries and 277,344,256 file bytes) took **0.774, 0.751, and 0.611 seconds** through publication. The median was **0.751 seconds**. Each run used a fresh target on the same filesystem. A recursive comparison, hard-link identity check, and symlink target check passed after every run. These checks and durable media flushes are outside the transfer timing.

## External SSD and transport experiments

The following macOS measurements come from a separate workload on December 16, 2026. Use the commands below to run the same stages on your own data.

### Run a comparison

Use a stable directory outside the checkout. Set `PTAR_TREE` relative to `PTAR_BASE`, which defaults to the working directory. The first two modes discard output. The backup mode needs a separate existing output directory with enough room for an archive. It allocates a 2.147 GB ring.

```zsh
export PTAR_BASE=/path/to/parent
export PTAR_TREE=photos
./scripts/bench.zsh readers 1 4 8 8 4 1
./scripts/bench.zsh compress 8
PTAR_DISK=/path/to/output ./scripts/bench.zsh backup 8
```

The script builds optimized binaries with Cargo. For CPU-specific tuning like the measured run, set `RUSTFLAGS="-C target-cpu=native"` before running the script. The batch size defaults to 32 and zstd uses level 2 with automatic threading. Set `PTAR_BATCH` and `PTAR_LEVEL` to vary them. Backup defaults to eight workers and uses a new directory for each run. The file retains its `.partial` suffix until the pipeline, zstd integrity test, and tar listing succeed.

Alternate trial order and compare medians. Record cache conditions, compressor settings, output bytes, and time through the final write. Measure [restore verification](verification.md) separately.

## Parallel tar generation

Each trial emitted 48,362,170,368 bytes across 308,102 entries to the null device. Times come from `ptar` in trial order. Cache state was uncontrolled.

| Workers | Seconds | MB/s | Entries/s |
| ---: | ---: | ---: | ---: |
| 1 | 31.453 | 1537.6 | 9795 |
| 4 | 15.023 | 3219.3 | 20509 |
| 8 | 12.479 | 3875.6 | 24690 |
| 12 | 12.152 | 3979.6 | 25353 |
| 16 | 11.902 | 4063.4 | 25887 |
| 24 | 11.761 | 4112.0 | 26196 |
| 32 | 11.570 | 4179.8 | 26628 |
| 8 | 13.074 | 3699.2 | 23567 |
| 4 | 14.628 | 3306.1 | 21062 |
| 1 | 30.660 | 1577.4 | 10049 |

Eight workers achieved most of the observed gain. Adding zstd level 1 with automatic threading to the eight-worker run took 15.897 seconds of wall time with output discarded.

## Compressed writes to an external SSD

The destination was a SanDisk Extreme 55DD on APFS over 1.25 GB/s USB. Two buffered sequential writes of 34.360 GB reached 908.3 and 909.4 MB/s. The pipeline used eight workers, one multithreaded zstd process, and a 2.147 GB ring with 1.048576 MB blocks.

| zstd level | Wall s | Output bytes | Writer waited for data, s | Reader waited for space, s | zstd CPU |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 28.121 | 25,822,488,623 | 0.010 | 7.639 | 197% |
| 3 | 28.031 | 25,239,566,128 | 0.595 | 6.977 | 299% |
| 5 | 38.478 | 25,033,806,258 | 12.831 | 4.127 | 517% |
| 1 | 28.174 | 25,822,488,623 | 0.029 | 8.317 | 197% |
| 2 | **27.683** | **25,552,100,196** | **0.037** | **7.964** | **232%** |

The fastest run processed **1.747 GB/s of tar input**. The relay reported **924.4 MB/s of compressed output** over its own 27.642-second interval. Levels 1 through 3 finished within half a second. Level 3 saved 313 MB over level 2. Level 5 saved another 206 MB and took over ten seconds longer.

These times exclude a durable flush and independent restore verification. The level 3 archive passed integrity and listing checks. The fastest level 2 run has no independent restore comparison on record.

## System tar baseline

Apple tar emitted 48,258,385,920 bytes with Mac metadata, extended attributes, and ACLs disabled. The compressed runs used zstd level 1 with automatic threading.

| Experiment | Elapsed seconds |
| --- | ---: |
| Fast Apple tar to null | 45.258 |
| Same plus zstd -1 -T0 to null | 47.832 |
| Uncompressed tar to SSD | 86.03 |
| Compressed directly to SSD | 83.93 |
| Compressed through dd, 65,536-byte input blocks and 1.048576 MB output blocks | 66.75 |
| Same with 8.388608 MB output | 69.59 |
| Compressed through a 2.147 GB ring, 1.048576 MB blocks | 55.762 |
| Same with an 8.590 GB ring | 58.591 |

With the 2.147 GB ring, the writer waited 28.495 seconds for data and the reader waited 3.158 seconds for space. At 8.590 GB the queue peaked at 3,973 of 8,192 blocks. The reader never waited for space, yet the writer still waited 31.746 seconds. That pointed to file reads as a useful place to try parallelism.

The two tar implementations emitted different byte counts. Compare restored trees across implementations. The measured times also reflect differences in headers, compression settings, and buffering.

## Thunderbolt transport baseline

A separate two-Mac experiment used system tar and a single uncompressed TCP stream over Thunderbolt Bridge. The Rust tools have no end-to-end network measurement here.

| Experiment | Observed result |
| --- | --- |
| iperf3, one completed TCP stream | 4.59 GB/s sent, 4.58 GB/s received |
| iperf3, eight streams | 4.61 GB/s sent, interrupted |
| 4.295 GB zeros, pv and nc | 295 MB/s |
| 8.590 GB zeros, pv and socat, 1.048576 MB blocks | 3.40 GB/s |
| 17.180 GB zeros, socat without pv | 4.67 GB/s at sender |
| Mac tar on a small-file tree to null | 9.350 s default, 1.727 s without Mac metadata, 0.996 s with xattrs and ACLs disabled too |
| System tar and socat, Mac to Mac | 96.67 GB counted by the sender interface in about 53 active seconds, approximately 1.82 GB/s |

The interface counts include other traffic and exclude idle samples outside the transfer window. The reported rsync dry run matched in the forward direction. The raw TCP experiment offered neither authentication nor encryption. See the [design](design.md) for the proposed SSH path.

## Automatic Thunderbolt selection by hostname

Two Apple silicon Macs, December 16, 2026. SSH chose a separate IPv6 interface for the hostname. Whisk bound both sides of the TLS payload to the physical Thunderbolt Bridge using IPv4. Each row is a fresh CLI invocation in each direction, including login and receiver acknowledgment, reusing a compatible helper. The 1.074 GB input repeats a random 1.048576 MB block. These are warm-cache end-to-end rates in decimal GB/s, with no compression. Each transfer was verified separately with SHA-256 and interface counter deltas. The bridge may count outgoing bytes more than once, so rates use file length and wall time.

| Trial | Push | Pull |
| --- | ---: | ---: |
| 1 | 2.359 | 2.024 |
| 2 | 2.339 | 2.131 |
| 3 | 2.293 | 2.203 |
| 4 | 2.294 | 2.085 |
| 5 | 2.353 | 2.212 |
| Median | **2.339** | **2.131** |

These are the final protocol 5 runs. Two earlier development runs using the same fixture had medians of 2.396 and 2.444 GB/s on push and 2.355 and 1.981 GB/s on pull. Different data, storage or cache conditions may give different results.

Reproduce with `cargo build --release --locked` and `python3 -B scripts/check-bridge.py HOSTNAME` on Macs with SSH configured, an active cable and sufficient temporary storage. This also exercises small files, forced SSH, the 8.388608 MB boundary, and conflicts. The normal SSH helper installation or upgrade applies.

## PairSync Update over Thunderbolt

On the same two Macs, each new folder contained one 268.435456 MB file made from a repeated random 1.048576 MB block plus a small file. Each cell is the median of three runs. The timer includes rechecking the preview, staging the large file, exclusive publication and the remaining rsync work. Initial preview, recovery preparation and final checksum verification ran outside the timer. Each run passed verification and the test also exercised Undo.

| Engine | Push time | Pull time |
| --- | ---: | ---: |
| Four SFTP connections | 0.705 s | 0.693 s |
| Whisk with direct TLS | 0.428 s | 0.412 s |
| Speedup | **1.65×** | **1.68×** |

These numbers describe the transfer step within PairSync. The standalone CLI table measures a different workload.

## Multi-source copies over a 5 GB/s Thunderbolt Bridge

Both Macs reported a nominal link rate of 5 GB/s. Five-second iperf3 runs bound to the bridge measured 4.710 GB/s push and 4.707 GB/s pull with one TCP stream. Four streams reached 4.701 and 4.709 GB/s. These are receiver rates from memory to memory.

### Four large files

Each run copied four 536.870912 MB files to an existing directory. Each file repeated its own random 1.048576 MB block. One process took all four paths. The two-process and four-process trials divided those same paths evenly among independent commands. Each used the SSH hostname, negotiated direct TLS over Thunderbolt, and emitted JSON progress.

| Concurrent Whisk processes | Push | Pull |
| ---: | ---: | ---: |
| 1 | 2.990 GB/s | 2.609 GB/s |
| 2 | 2.901 GB/s | 2.728 GB/s |
| 4 | 2.717 GB/s | 2.682 GB/s |

Medians cover three trials each, from launching the first process through exit of the last. Each direction passed an independent SHA-256 comparison of every file. The extra processes modestly improved median pull throughput and reduced push throughput. Independent processes also repeat setup and have separate publication boundaries.

### A folder and three files

The mixed batch held 4,096 random files of 131,072 bytes each in 32 subdirectories, one empty directory, a symlink, a hard link across selected roots, a three-byte hidden file, and a 536.870912 MB random file from a second parent. Whisk reported 4,099 file paths, 4,134 entries, and 1,073,741,827 payload bytes. The destination contained only the selected items.

| Single Whisk invocation | Push | Pull |
| --- | ---: | ---: |
| Direct TLS, hostname | 1.945 GB/s | 1.099 GB/s |
| Four SSH channels, bridge address | 0.885 GB/s | 0.835 GB/s |

The mixed test alternated transports for three rounds with the same source. Bridge interface counters confirmed the cable carried the payload. Direct TLS used an existing destination for push and a new destination for pull. SSH used the reverse layout. These are end-to-end workload measurements. In six additional rounds with freshly generated fixtures, direct TLS medians were 2.268 GB/s push and 1.951 GB/s pull.

The mixed and fresh runs use Whisk's elapsed time through publication and acknowledgment, with JSON progress enabled. Independent verification compared names, modes, nanosecond modification times, SHA-256 content hashes, link targets, and hard-link groups. A first-install check exposed an installer mask affecting symlink permissions. Two fresh installations passed the same comparison after restoring the account's mask before starting the helper. [Individual trials](multi-source-trials.csv) include separate verification times. All copies use buffered I/O without a durable flush.

## Encrypted Thunderbolt transfers with a connected SSH session

Two Apple silicon Macs copied four files in one Whisk command on December 17, 2026. The 5 GB/s bridge sustained about 4.71 GB/s in the raw TCP test. Whisk 0.2.0 reached **4.21 GB/s** on the median of three 6.442 GB pushes with an authenticated SSH connection on the bridge. A separate thread for socket writes measured 4.214 GB/s in the same series. That difference did not justify the extra thread.

With the final receiver build on both Macs, all three 6.442 GB pushes with SSH connected exceeded 4 GB/s. In the same alternating comparison, the release median was 4.125 GB/s. Separate 8.590 GB runs measured standalone CLI performance including login.

| Push setup | Trial 1 | Trial 2 | Trial 3 | Median |
| --- | ---: | ---: | ---: | ---: |
| 6.442 GB, existing SSH connection over Thunderbolt | 4.150 | 4.125 | 4.238 | **4.150 GB/s** |
| 8.590 GB, fresh SSH login by hostname | 3.928 | 3.984 | 4.084 | **3.984 GB/s** |

### Receive buffering

At 4 GB/s, 2.097152 MB of queued data covers about half a millisecond of disk stalls. The receiver can continue decrypting for about 16 ms with 67.108864 MB. Each row shows the median of three pulls per configuration, alternating builds on the two Macs.

| Total payload | Release, 2.097152 MB | 16.777216 MB | 67.108864 MB | 134.217728 MB |
| --- | ---: | ---: | ---: | ---: |
| 3.221 GB | 2.632 GB/s | 3.098 GB/s | **3.493 GB/s** | — |
| 6.442 GB | 2.470 GB/s | — | **3.160 GB/s** | 3.174 GB/s |

The 67.108864 MB queue improved median pull speed by 33% and 28% for these workloads. The larger queues used 1.048576 MB blocks. The release used 262,144-byte blocks. Only receivers on verified Thunderbolt routes use the larger queue. The sender, TLS settings, archive, and wire protocol are unchanged.

### Measurement details

[Trial data](encrypted-trials.csv) includes the exploratory runs and slower results. Each file repeats its own random 1.048576 MB block without compression. Each invocation ran with JSON progress and four source paths, a fresh destination, and a matching helper in an isolated remote home. The timer ran from process launch through receiver acknowledgment and process exit. Each copy passed an independent SHA-256 check of all four files outside the timer. Bridge byte counters and the negotiated route confirmed that TLS 1.3 with AES-128-GCM carried the payload over the cable. These are buffered file copies without a forced disk flush.

- **fresh** includes SSH login by hostname. **shared** uses an existing SSH session to the hostname. **bridge** uses an SSH session already connected over the cable, as in PairSync. All three include TLS setup. PairSync's comparison and final verification are separate from this measurement.
- **release** is the signed 0.2.0 CLI. **candidate** enables the 67.108864 MB queue on verified bridges. The queue trials set the capacity directly. Other experiments tested socket read-ahead, sender timing instrumentation, a separate socket writer, file preallocation, and smaller TLS writes.
- For the pull comparisons we pushed a fixture once, verified it, removed the local source, and pulled repeatedly to fresh paths. The round-trip series retained both local copies during each pull. Local storage was 98% full before testing and had about 12 GB free with both copies present. That series measured 3.398 GB/s push and 1.737 GB/s pull. Background activity and storage conditions varied between series.

For context, a separate local test wrote four 1.074 GB files in 1.048576 MB blocks at 5.129, 5.455, and 4.360 GB/s. Immediate cached reads reached 30.377, 28.432, and 27.998 GB/s. One preliminary harness run blocked the SSH configuration query and fell back to SSH payload transport. We stopped it, fixed the harness, and required a verified Thunderbolt route for every timed copy.

## Large file headers over Thunderbolt

On December 17, 2026, two Apple silicon Macs tested the PAX size override with an optimized sender and an existing WHISK-7 receiver. Both tests pushed a single synthetic file through PairSync over a verified Thunderbolt route with SSH already connected. Each result is one run.

| Test | Bytes | Copy time | GB/s |
|---|---:|---:|---:|
| Whisk selection stream | 19,263,858,688 | 4.454 s | 4.33 |
| PairSync Copy | 8,589,934,595 | 2.114 s | 4.06 |

The selection test called the transport directly with a sparse, mostly zero-filled fixture containing markers at the start, at byte offset 8,589,934,592, and at the end. SHA-256 matched on both Macs outside the timer. The Copy test used a dense file of repeated bytes plus a three-byte tail. Its timer ran through staging acknowledgment. Verification, publication, and Undo preparation brought the total to 4.125 s. Whisk carried the payload without fallback.

## Experimental compression and sparse writes

On December 17, 2026, two Apple silicon Macs connected by a 5 GB/s Thunderbolt Bridge ran a disposable prototype based on `940547e`. The [140 trials](compression-trials.csv) passed independent SHA-256 comparisons over 497.95 GB of logical data. The prototype used a private helper protocol. Production Whisk sends the uncompressed archive over TLS. OpenSSH compression only affects traffic carried by SSH.

The fastest single push reached **6.885 GB/s** with Zstd fast 5 on four files totaling 4.295 GB. Each repeated a 1.048576 MB sample containing 131,072 random bytes followed by 917,504 zero bytes. The framed stream was 539,359,827 bytes. The fastest pull reached **5.496 GB/s** on a separate long-zero-run trial. These are effective file rates. Neither direction demonstrated a sustained 6 GB/s median. The local disk was about 98% full and other builds were running.

For confirmation, each data region contained fresh random bytes. Four files totaled 4.295 GB per invocation. The table gives medians of three trials per direction, reversing the order of methods for the middle trial. SSH was already connected. Timing ran from CLI startup through publication, acknowledgment, and exit. Hashing and setup of the SSH master were outside the timer. There was no forced disk flush.

| Data then zeros | Method | Push GB/s | Pull GB/s |
| --- | --- | ---: | ---: |
| 1.048576 MB then 7.340032 MB | Uncompressed TLS with hole punching | 2.485 | 2.386 |
| 1.048576 MB then 7.340032 MB | LZ4 with hole punching | 4.802 | 4.630 |
| 1.048576 MB then 7.340032 MB | Zstd fast 5 with hole punching | 4.907 | 2.212 |
| 1.048576 MB then 7.340032 MB | Apple LZ4 with hole punching | 3.880 | 2.465 |
| 131,072 bytes then 917,504 bytes | Zstd fast 5 with ordinary writes | 4.457 | 0.716 |
| 131,072 bytes then 917,504 bytes | Zstd fast 5 with hole punching | 4.531 | 5.278 |

The APFS receiver tested trailing 65,536-byte regions for zeros before deallocating those ranges in newly staged files. All [36 explicit hole-punching trials](compression-allocation.csv) used 536.870912 MB of allocated space per 4.295 GB copy. Seeking over zeros alone did not reliably preserve holes after close. No tested codec saved meaningful space on incompressible blocks.

In the CSV, `extent` and `fresh` are the long and short runs above. The `vm`, `logs`, and `random` fixtures repeat a distinct 1.048576 MB sample per file. The 134.217728 MB trials are startup checks. Codec suffixes give encoder and decoder worker counts for ordered 1.048576 MB blocks. `holes` means seek only and `punch` means explicit hole punching. `lz4` and `fast` use LZ4 accelerations 1 and 8, `z1` and `z5` are Zstd levels -1 and -5, `apple` and `lzfse` use Apple Compression, and `pages` omits all-zero 16,384-byte pages using a bit mask. `raw` is uncompressed TLS. `ssh` and `sshz` use one SSH channel without and with zlib. Framed bytes exclude TLS overhead. Outgoing bridge counters can double-count bytes.

## PairSync staging checks on macOS

On December 20, 2026, two Apple silicon Macs used a verified Thunderbolt link to pull 381,003,600,000 logical bytes in 3,400,581 files. PairSync 0.15.1 took 176.13 seconds through Whisk acknowledgment and 24.58 seconds to finish. The parallel development build took 189.43 and 5.47 seconds respectively. Most files were empty and the payload used clones of a 1 GB random file. These are single runs with different test launch contexts.

Checking the same destination separately with `--whisk-check-stage` took 23.98 seconds with the serial helper and 5.79 seconds with the parallel helper. The complete output receipts matched, including the Undo digest. On the first destination the prototype took 5.81 seconds and the serial helper took 24.37 seconds. See the [PairSync benchmark](https://github.com/shreeve/pairsync/blob/main/docs/whisk-benchmark.md#parallel-staging-check-on-a-381-gb-tree) for the fixture and timing boundaries.

### Indexed folder checks

December 20, 2026. On a synthetic 3,707,602-entry nested tree, the prior staging helper took 50.88 and 50.28 seconds to check metadata. The indexed helper took 10.85 and 10.73 seconds between those runs. The Undo digest, original tree digest, counts and byte totals matched. Peak resident memory increased from about 4.7 to 30 MB. These isolated checker times exclude transfer and schedule generation. See the [PairSync measurements](https://github.com/shreeve/pairsync/blob/main/docs/whisk-benchmark.md#indexed-checks-on-nested-folders) for the layout and a separate end-to-end Thunderbolt test.
