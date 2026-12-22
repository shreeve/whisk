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

For the engine-13 development bundle, see the [400 GB streaming push
and profile](#sustained-400-gb-transfer-profile) and the [million-file
streaming results](#streaming-one-million-small-files).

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

**Engine-12, 400 GB, 2,000 files.** December 21, 2026. Release library
harness based on `870e77d` with working changes and the helper packaged with
PairSync 0.16.0-dev (25d1). The bundled and remote helper digests matched
before and after the run. One connected push over verified Thunderbolt took
**208.5540 s (1.918 GB/s)** through receipt and process exit. Approval took
0.1524 s. From review start, the controller saw staging at 0.174932 s,
publication at 207.357573 s, and final verification at 208.257719 s.
The optional internal data reread was off. Independent receiver inventory,
sizes, link counts, and SHA-256 passed in **263.310 s** more, or **471.864 s**
combined. Bridge counters covered at least 400,000,000,000 transmitted bytes.

Reproduce with `python3 -B scripts/measure-bridge.py "$peer" --engine --400gb-clone-push`.
Each 200 MB file has one of five random prefixes and a distinct 4,096-byte
tail. APFS clones share most of the source blocks. All 2,000 expected hashes
are distinct. This warm-source workload needs more than 12 GB free on the
sender and 500 GB on the receiver. It missed the 4 GB/s target. It used ten
times the file count of the engine-9 run, and independent hashing also took
longer. These unpaired measurements on shared hosts cannot isolate the cost of
file size, concurrent load, or engine changes. Cold reads, reverse direction,
forced flushes, and UI refresh remain outside this measurement.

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

**Separate scheduling experiment.** A disposable build let workers install small files in mixed batches while the ordered reader streamed each large file. Push trials took 2.7463, 2.6817, and 2.6226 s. Pulls took 3.3787, 2.4294, and 3.1651 s. All independent checks passed. Median staging intervals were 2.160 and 2.567 s. Quick comparisons, which bypass this code, also sped up to 0.634 and 0.499 s. The controls moved substantially between series. The [alternating receiver trials](mixed-scheduling.md) support four scoped workers on mixed batches; the 48.86% improvement applies to receiver work alone.

**Engine-12, connected Thunderbolt upload.** Use `--engine --mixed-clone-push --connected-only --rounds 3 --compare` when source space is limited. The fixture uses 100 distinct large files, 1,900 APFS clones, and 18,000 distinct small files. All 4,000,000,000 bytes travel over the cable. Independent inventory and SHA-256 checks passed. Shared machines, warm source, engine rereads off, Whisk `870e77d` with working changes. Matching helper SHA-256 on both Macs: `9fb00749adf1833a2dacbc074203c5945e16e9b912bfbe5640abf5e6ef137102`.

| Seconds | Trial 1 | Trial 2 | Trial 3 |
|---|---:|---:|---:|
| Review | 0.4614 | 0.4152 | 0.4165 |
| Staging begins | 0.628885 | 0.579328 | 0.586632 |
| Publication begins | 5.296368 | 4.887466 | 4.985302 |
| Verification begins | 5.306401 | 4.897484 | 4.995314 |
| Through acknowledgment and exit | 5.6784 | 5.0912 | 5.1929 |
| Independent receiver check | 3.765 | 3.740 | 3.578 |
| Warm Quick Mode review | 0.813626 | 0.795556 | 0.819390 |
| Warm full review | 2.079513 | 2.078613 | 2.075615 |

Phase starts are cumulative samples. The last three rows are separate durations. Median elapsed time was 5.1929 s (0.770 GB/s); staging through prepublication validation took 4.399 s at the median. Even that interval exceeds the 1.600 s budget for 2.5 GB/s. The fixture and load differ from the distinct-file series. Neither direction of a cold, unique-file trial can be inferred from these uploads.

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

## Reviewed workload profiler

Use `ripsaw run -j pairsync:check --max-job 1 -t 15m -- python3 -B scripts/profile-sync.py --case small wide multi repeat incremental mirror --count 4096 --route pull` from the checkout. Select `local`, `push`, or `pull`. SSH uses a disposable loopback server. `--verify` adds the engine's independent rereads. The harness separately checks file bytes, counts, and absence of links. Use `--save-build` with a new scratch directory at each revision, then `--baseline DIR --candidate DIR --pairs 4` to alternate order. The profiler builds with `profile-sync`; ordinary builds contain none of its clocks or counters.

JSON lines report nanoseconds through receipt, separate independent validation, and phase counters in the test process. On pushes the detailed receiver counters live in a different process; zeros there do not measure receiver work. `RPC_NS` includes work inside a channel operation. `LIST_NS` and `METADATA_NS` count overlapping worker time in sorted enumeration and attribute-name queries. Never add those to wall time. Comparison includes connection and helper setup. The synthetic workload uses 8 bytes per file, 1,000 per directory, one selected root or four for `multi`, and one changed file in 100 for `incremental`. `wide` puts every file directly under one root. `mixed` writes nine 4,096-byte files per 1,963,136-byte file.

`folders` uses one file per directory. `PEAK_RSS_BYTES` includes fixture creation and is a process lifetime high-water mark. `WORKER_NS` sums elapsed time inside parallel staging workers, including `READER_WAIT_NS` spent acquiring the ordered receiver lock. Counts of assigned rows and logical bytes describe work distribution; they do not prove a successful copy. `METADATA_COMPARE_NS` includes local metadata equality checks and `METADATA_APPLY_NS` includes installation and any follow-up check.

`--warm-helper` copies and checks the matching executable in each disposable
SSH home before timing. Without this flag each timed connection includes
helper installation. `adjacent-update` and `adjacent-mirror` select an
unchanged file beside a new directory and independently verify its contents,
identity, and change time.

Use `--stream --case folders small --pairs 10 --count 2048` to alternate
ordinary and streaming folder Copy in one release build. For SSH add
`--route push --warm-helper` or `--route pull --warm-helper`. Add
`--reuse-login` to keep one pinned login and matching helper for the
entire run against new fixtures. The profiler builds under `target/profile-sync`
to isolate instrumented executables from release and packaging checks.
Always give scratch checkouts their own Cargo target directory. Two
standalone SSH checks picked up an experimental helper path when a
concurrent benchmark reused their Cargo output directory. The unmodified
assertions passed with a dedicated release binary. In single-root
Copy tests `first_private_ns` samples the first fixture file for matching
bytes approximately every millisecond. A null sample means the observer
missed the private name. This clock starts before comparison. On physical
Thunderbolt, `scripts/measure-bridge.py "$peer" --engine --stream` accepts
`--mixed`, `--mixed-clone-push`, or `--400gb-clone-push`. The latter uses
one selected directory and a warm source. Each run checks the receiver's
inventory, per-file SHA-256, and bridge interface traffic separately.

### Phase samples on the second Mac

Engine-12 release profiler, `870e77d` with working changes. APFS on a shared Apple silicon Mac. Freshly generated data, optional rereads off, one trial per row. SSH runs used a disposable loopback server on that Mac. The mixed case repeats a per-file eight-byte pattern and uses 20 folders. All independent destination inventories and bytes passed. Wall times in seconds:

| Workload | Compare | Approve | Preflight | Install | Validate | Seal | Publish | Reconcile | Through receipt | Independent |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 100,000 tiny, local | 0.169 | 0.052 | 0.559 | 12.587 | 2.381 | 0.136 | 0.029 | 1.743 | 17.675 | 11.211 |
| 20,000 mixed, SSH pull | 0.438 | 0.040 | 0.201 | 49.258 | 0.716 | 0.020 | 0.010 | 0.657 | 51.515 | 4.554 |
| 1,000,000 tiny, SSH pull | 4.545 | 0.221 | 15.572 | 175.596 | 25.364 | 0.650 | 0.203 | 16.863 | 239.041 | 110.717 |

The local copy used 100,000 clones. Receiver peaks were 9.62, 15.01, and 11.45 MB respectively; peer process memory was unavailable. The million-file case had 1,001 directories, 8,814 installation batches, and 23,464 `STAT` requests. Preparation consisted mostly of preflight: initial journal setup took under 1 ms. The staging interval included 25.364 s of validation as well as installation. Across 31,252 worker invocations, 359.840 of 690.399 summed worker seconds were spent waiting for the ordered reader. These waits overlap other work. The historical Thunderbolt workload had six-byte files and 1,101 directories; this eight-byte loopback workload locates costs without establishing a matched speed comparison.

On the same Mac a fresh local Quick Mode comparison of one million matching
files took 5.340 s. All one million matched by size and time. The job reached
receipt at 6.215 s; the independent inventory and byte check took 169.515 s.
Peak memory was 11.19 MB. One warm local run gives no timing guarantee for
remote comparisons. A time limit interrupted the next fixture's setup; its
partial results are excluded.

Two further local trials on that Mac passed independent inventory and byte
checks. A million-file Update with 1% edited took 5.174 s to compare, 0.145 s
to approve, and 12.087 s through receipt. It matched 990,000 files in Quick
Mode and cloned 10,000. The independent check took 153.838 s; peak memory
was 12.21 MB. Mirror removing 100,000 files and retaining one took 0.118 s
to compare, 0.044 s to approve, and 27.870 s through receipt, including
17.585 s publishing and 8.290 s reconciling. Independent check: 0.004 s;
peak memory: 9.98 MB.

### Physical Thunderbolt: one million small files

One connected push between shared Apple silicon Macs, release engine-12
profiler based on `870e77d` with working changes. The two isolated helpers
matched byte for byte. The source was a selected APFS tree with 100 folders,
10 subfolders each, and 1,000 six-byte files per subfolder. The files had
distinct inodes backed by clones. Optional rereads were off. The receiver
checked every name and file independently after inspection.

| Files | Review | Ready | Receipt | Inspection | Independent check | Fresh repeats | Edited comparison |
|---|---:|---:|---:|---:|---:|---|---:|
| 20,000 | 0.593 | 0.596 | 4.208 | 4.500 | 0.833 | 0.781, 0.775 | 0.735 |
| 1,000,000 | 14.161 | 14.299 | 282.981 | 290.596 | 68.013 | 37.098, 34.791 | 34.228 |

Times in seconds are cumulative through inspection. Each subsequent column
measures a separate operation. Repeats walked warm trees. Controller peak
was 10.47 MB during Copy and at most 10.64 MB on repeats. Receiver peak
was 12.49 MB during Copy.

The million-file receiver spent 32.731 s in preflight, 166.085 s installing,
36.394 s validating, 0.552 s sealing, 0.194 s publishing, and 32.620 s
reconciling. It issued 23,467 `STAT` requests and processed 8,914 installation
batches. Across 31,252 worker invocations, 328.318 of 651.625 summed worker
seconds were spent waiting for the ordered reader. Worker times overlap.
The workload missed the 30 s receipt, 10 s repeat, and 2 s preparation targets.
The historical engine-9 default run reached receipt at 187.192 s. This
run was slower; load, instrumentation, and changes between builds prevent
attributing the difference to one change. The phase breakdown identifies
installation and repeated validation as the largest costs.

### Batched Mirror validation

Four alternating loopback SSH pairs on disposable APFS, release builds during engine-12 development, compared individual and batched absence queries. Each trial used 4,096 files, retaining one file in Mirror or adding all files in the Copy control. No optional engine rereads. Times include connection, review, approval, and receiver acknowledgment. Independent inventories passed. The trial ran on a shared machine; individual timings varied considerably.

| Case | Individual (ms) | Batched (ms) | Median change |
|---|---|---|---:|
| Mirror pull | 1914, 1930, 2890, 3101 | 1449, 1327, 2554, 3727 | −17.0% |
| Mirror push | 2906, 2825, 3119, 2286 | 2603, 1897, 1720, 1651 | −36.9% |
| Copy pull | 847, 994, 964, 1037 | 865, 697, 1169, 1022 | −3.7% |
| Copy push | 662, 640, 1289, 741 | 629, 594, 643, 1809 | −9.4% |

Pull `MISS` requests fell from 16,380 to 4,191: 32 batches in each of three validation passes plus 4,095 live requests immediately before displacement. Source nonempty checks still run separately. These figures establish loopback behavior only.

### Combining a checked directory close with the next listing

Rejected prototype. Six alternating pairs on shared APFS, engine-12 release
with profiling, disposable loopback SSH, 512 eight-byte files, rereads off.
Each trial used a new fixture, checked all names and bytes independently, and
included session setup through receipt. A used explicit `NEXT`; B rechecked
the prior pinned directory at the next `LIST` and sent a final `NEXT`. Pull
close requests fell from 514 to 1 on the one-file-per-folder case. Results
in ms, in trial order:

| Case | A | B | Median A / B |
|---|---|---|---|
| Folders pull | 720.94, 540.20, 614.66, 667.93, 677.00, 620.54 | 612.76, 528.15, 694.75, 612.20, 519.00, 520.49 | 644.24 / 570.18 |
| Folders push | 563.59, 652.54, 649.80, 664.09, 639.04, 667.72 | 544.77, 526.52, 676.28, 746.91, 663.08, 638.99 | 651.17 / 651.04 |
| Single directory pull | 412.01, 453.71, 315.19, 336.43, 345.14, 440.06 | 321.40, 347.28, 363.87, 476.88, 524.29, 495.25 | 378.58 / 420.38 |
| Single directory push | 466.95, 459.45, 326.06, 418.04, 336.89, 323.34 | 410.52, 345.36, 339.58, 463.72, 456.65, 420.80 | 377.47 / 415.66 |

Peak controller memory was under 10 MB. Folder pull improved 11.5%, push
was flat, and both controls regressed more than 10%. Setup time varied
substantially. Keep explicit `NEXT` in production.

**Overlapping explicit checks in Update.** An engine-13 loopback experiment
sent the next listing request before reading the preceding `NEXT` reply.
It required that reply before accepting any new rows. Copy and Mirror kept
their existing ordering. Helpers `9276a369` / `b32842b5`, six alternating
pairs per workload, warm helper, fresh login per job. All 72 independent
checks passed. The 2,400-file shape used 480 folders of five files; pulls
issued 482 listings, 482 `NEXT` checks, and 480 metadata requests in each
arm. Incremental Update changed 24 files. The 8,000-file controls used
eight groups. Controller peak during comparison stayed below 8.70 MB.
Median times in ms; savings calculated within pairs.

| Case | Comparison A / B | Savings | Receipt A / B | Savings |
|---|---:|---:|---:|---:|
| Nested repeat pull | 403.16 / 375.51 | 7.68% | 552.57 / 524.59 | 6.89% |
| Nested repeat push | 272.77 / 254.11 | 5.07% | 434.98 / 405.57 | 6.24% |
| Nested incremental pull | 284.92 / 260.83 | 7.46% | 448.97 / 426.08 | 4.53% |
| Grouped repeat pull | 288.54 / 326.05 | −0.99% | 336.71 / 375.21 | −1.04% |
| Grouped repeat push | 302.80 / 293.93 | 0.11% | 351.81 / 344.88 | 0.10% |
| 4,000-file Copy push | 119.76 / 118.65 | 0.07% | 435.88 / 434.93 | −0.27% |

The nested Update improvement fell short of 10%. Retain the explicit
acknowledgment before requesting another listing.

### Remote version checks and SSH response buffering

Engine-12, `870e77d` plus working changes, release profiler, shared APFS,
fresh disposable loopback SSH connections, rereads off. Each pair alternated
order and checked inventory and bytes independently. Times in ms through
receipt. A is production, B the isolated prototype. Positive paired savings
mean the candidate took less time.

| Trial | A | B | Paired savings |
|---|---|---|---:|
| Pin each same-parent `STAT` run, pull 8,192 files | 1311.62, 1266.93, 1249.06, 1287.15, 939.09, 1302.89 | 1154.32, 1307.00, 1100.06, 1143.76, 1019.31, 1172.55 | 10.57% |
| Repeat pull 2,048 | 488.83, 405.28, 462.73, 367.33 | 381.81, 361.34, 471.10, 373.02 | 4.65% |
| Incremental pull 4,096 | 578.43, 428.39, 666.76, 558.35 | 471.85, 677.98, 548.30, 484.72 | 15.48% |
| Gather SSH replies, pull 4,096 | 832.55, 872.96, 758.61, 846.31, 841.75, 924.09 | 934.15, 749.41, 793.80, 991.73, 989.30, 762.24 | −8.42% |
| Gather, push 4,096 | 823.53, 754.36, 898.61, 899.28, 724.42, 651.68 | 800.68, 721.13, 762.15, 813.94, 718.75, 785.32 | 3.59% |
| Gather, mixed pull 500 | 697.86, 800.37, 831.67, 1074.44 | 714.86, 774.65, 1192.72, 975.22 | 0.39% |
| Gather, incremental pull 4,096 | 716.95, 603.27, 413.45, 397.35 | 651.19, 520.21, 548.63, 549.03 | −11.76% |

The `STAT` prototype checked each parent before and after a run. Median
preflight fell from 36.88 to 24.53 ms. However, comparison, which does
no execution `STAT` work, fell from 374.18 to 312.65 ms. Median time after
comparison fell only from 876.34 to 851.17 ms, and the incremental control
rose from 76.88 to 84.54 ms. Keep individual checks pending stronger evidence
and verification of parent disappearance during a run. Gathering up to
32,768 bytes per regular file before streaming failed both performance gates.
Controller peak stayed below 9.85 MB for `STAT` and 12.69 MB for gathering.
Peer peaks were unavailable.

### Two outstanding metadata requests

Rejected engine-12 prototype, `870e77d` with working changes, release
builds, shared APFS, warm loopback SSH helpers, optional rereads off.
A waited for each metadata `HASH` reply. B could send two ordered requests
of up to 128 candidates each when the combined encoding fit in 32,768 bytes.
Each repeat had 16,384 Quick Mode matches and 131 metadata requests. The
4,096-file incremental control had 4,055 matches and 33 requests; the
4,096-file Copy control had neither. Counts agreed within each pair and all
48 independent inventories and byte checks passed.

Six alternating pairs per workload. Elapsed times in ms; paired savings
are the median percentage saved within each pair.

| Workload | A | B | Median A / B | Paired savings |
|---|---|---|---|---:|
| Repeat pull, compare | 465.55, 464.30, 612.84, 624.45, 485.17, 621.23 | 487.73, 596.06, 474.93, 613.62, 597.02, 466.62 | 549.00 / 541.89 | −1.51% |
| Repeat pull, receipt | 525.18, 526.81, 670.86, 690.47, 548.61, 674.06 | 546.85, 654.28, 542.79, 672.36, 659.70, 522.86 | 609.74 / 600.57 | −0.75% |
| Repeat push, compare | 598.47, 607.77, 622.49, 644.12, 603.60, 588.56 | 476.59, 521.99, 640.65, 636.06, 588.73, 580.58 | 605.69 / 584.66 | 1.91% |
| Repeat push, receipt | 649.72, 663.01, 675.78, 710.41, 658.82, 642.55 | 531.82, 577.21, 693.93, 687.05, 650.84, 643.82 | 660.92 / 647.33 | 2.25% |
| Incremental pull, compare | 210.15, 204.44, 218.23, 220.71, 204.27, 206.79 | 200.51, 205.33, 207.17, 204.88, 202.58, 239.21 | 208.47 / 205.11 | 2.71% |
| Incremental pull, receipt | 290.41, 279.03, 293.32, 306.25, 282.06, 289.87 | 263.82, 277.09, 280.09, 294.47, 276.36, 308.72 | 290.14 / 278.59 | 2.93% |
| Copy push, compare | 307.11, 116.58, 186.50, 218.12, 135.43, 122.46 | 204.99, 223.29, 124.79, 147.00, 183.16, 223.90 | 160.97 / 194.08 | −1.32% |
| Copy push, receipt | 623.00, 431.15, 495.67, 544.14, 446.67, 460.64 | 528.20, 539.32, 449.67, 472.57, 506.26, 542.07 | 478.16 / 517.23 | −2.03% |

Controller peaks were 9.37 MB for A and 9.55 MB for B. Peer peaks were
unavailable. Neither repeat direction met the 10% improvement threshold.
Keep one outstanding metadata request.

### Overlap during live Mirror checks

Rejected engine-12 prototype on shared APFS, `870e77d` with working changes.
B pipelined `MISS` and `STAT` without reusing absence decisions. Six alternating
loopback SSH pairs per row, 4,096 files, optional rereads off. Each Mirror
fixture retained one file. The first series included helper setup. The second
preinstalled the exact helper in an isolated home before starting each timer.
Independent destination checks passed. Time through receipt in ms:

| Trial | A | B | Paired savings |
|---|---|---|---:|
| Mirror pull | 2252.89, 1741.48, 2824.00, 3011.87, 2959.55, 3385.62 | 2290.34, 2126.79, 2241.78, 3011.28, 2700.05, 2846.83 | 4.39% |
| Mirror push | 3270.07, 3002.34, 3167.42, 3353.15, 4027.43, 2536.90 | 3270.06, 2744.40, 3990.65, 3129.28, 2825.34, 3140.59 | 3.34% |
| Copy pull | 628.06, 672.74, 710.33, 698.29, 749.32, 717.01 | 975.82, 1142.71, 966.95, 971.92, 1166.95, 1013.97 | −48.39% |
| Copy push | 810.54, 503.20, 571.61, 650.56, 827.58, 573.91 | 888.97, 668.04, 789.37, 739.23, 1052.18, 729.04 | −27.08% |
| Warm Mirror pull | 2008.25, 2255.30, 2047.22, 1964.37, 2050.23, 2147.66 | 1636.99, 1693.99, 1738.21, 1620.25, 1615.71, 1661.03 | 19.84% |
| Warm Mirror push | 2043.06, 2059.07, 2051.36, 2019.69, 1953.87, 2344.27 | 1684.50, 1839.93, 1784.91, 1686.59, 1650.54, 1615.22 | 16.01% |
| Warm Copy pull | 748.56, 551.78, 558.84, 481.12, 658.04, 568.38 | 599.75, 522.27, 555.14, 548.15, 561.78, 561.54 | 3.28% |
| Warm Copy push | 638.55, 589.14, 532.97, 505.35, 743.63, 510.54 | 595.15, 591.53, 692.14, 774.03, 750.42, 636.93 | −12.83% |

Helper setup skew affected the first series. The warm Copy push control
still exceeded the 5% regression limit. Keep the separate live checks.

### Local mixed file workers

Same release source and timing boundary, local APFS, fresh inputs, optional
rereads off. B allowed four workers when a batch contained at least 32 files
of at most 1,048,576 bytes and none above 2,097,152 bytes. Independent
checks passed. The smaller mixed trial missed the 10% gate. At 4,096 files
median time fell from 2115.26 to 1539.58 ms, but both controls regressed
over 5%. Peak memory stayed below 14.80 MB in the larger trial. Rejected.

| Files and case | A (ms) | B (ms) | Paired savings |
|---|---|---|---:|
| 1,280 mixed | 439.15, 334.84, 409.88, 304.79, 328.19, 353.94, 341.82, 291.55 | 326.22, 265.01, 373.78, 282.58, 275.95, 322.71, 357.78, 360.81 | 8.82% |
| 2,048 small | 267.28, 256.15, 232.46, 323.41, 294.90, 322.84 | 266.75, 261.91, 225.68, 302.42, 277.89, 237.87 | 4.34% |
| 2,048 incremental | 114.33, 125.68, 133.33, 138.57, 114.23, 124.38 | 116.58, 116.85, 131.49, 145.79, 165.78, 125.83 | −1.56% |
| 4,096 mixed | 2642.49, 2217.17, 2171.10, 1417.86, 2059.42, 1549.16, 2176.86, 1952.75 | 1660.69, 1547.72, 1444.76, 1343.03, 1409.96, 1539.76, 2137.44, 1539.39 | 25.68% |
| 4,096 small | 526.88, 285.11, 273.11, 288.20, 282.40, 276.05 | 316.82, 321.27, 335.17, 298.42, 282.24, 322.75 | −8.11% |
| 4,096 incremental | 124.16, 127.73, 123.18, 142.86, 120.90, 124.36 | 132.06, 138.84, 122.96, 129.77, 134.24, 129.68 | −5.32% |

### Reusing the streaming receive buffer

An isolated engine-13 build retained one buffer of at most 1,048,576 bytes
on each connection, separate from the small-file workers. The first test
fixture encoded an empty file with a zero-length span. The parser rejected
it. The corrected fixture tested rejection explicitly, then transferred
nine files with verification, including empty files with no spans, short
files after long ones, and files crossing block boundaries. All 199 enabled
library tests passed.

Six alternating loopback SSH pairs per shape, with fresh logins, matching
preinstalled helpers (`9276a369` / `83851d1a`), streaming Copy, and optional
rereads off. All 48 independent inventory, content, and metadata checks
passed. Mixed: 1,000 files totaling 200 MB. Small: 4,000 eight-byte files.
Medians in ms. Savings use individual pairs.

| Shape | Receipt A / B | Paired savings | Independent check A / B |
|---|---:|---:|---:|
| Mixed pull | 559.15 / 559.11 | 0.02% | 67.68 / 67.23 |
| Mixed push | 727.18 / 687.14 | −9.75% | 84.40 / 77.77 |
| Small pull | 497.76 / 494.78 | 1.49% | 187.17 / 161.76 |
| Small push | 553.64 / 541.80 | 2.50% | 156.98 / 155.52 |

Mixed push varied widely, including a 2,451 ms candidate receipt.
Controller peak on mixed pull rose from 12.30 to 13.40 MB. Keep the
existing buffer lifetime.

### Larger buffers on physical Thunderbolt

Same release source, encrypted 4 GB mixed-clone push, connected SSH, shared
Macs, warm source, optional rereads off. B buffered eligible files up to
2,097,152 bytes per worker. The first four alternating pairs took
4.8003, 6.2314, 5.6076, 5.7411 s (A) and 4.7709, 4.7290, 5.5508, 4.8109 s
(B). Paired savings were 8.61%. Independent inventory and SHA-256 took
3.733, 3.505, 3.519, 3.322 s (A) and 3.610, 3.737, 3.503, 3.441 s (B).

Six confirmation pairs used isolated matching helpers and counters at both
ends. Every independent inventory and SHA-256 passed.

| Measurement | A | B |
|---|---|---|
| Through receipt and exit (s) | 5.5248, 6.5642, 6.2389, 5.3992, 5.6813, 5.2137 | 5.5402, 5.3928, 6.0332, 4.9715, 6.3069, 5.5462 |
| Independent check (s) | 3.223, 3.399, 3.235, 3.253, 3.593, 3.487 | 3.334, 3.296, 3.252, 3.401, 3.549, 3.469 |
| Sender / receiver peak (MB) | 12.86 / 14.27 | 12.55 / 53.79 |
| Median installation (s) | 4.1554 | 4.1580 |

Median elapsed time was 5.6030 versus 5.5432 s, with 1.51% median paired
savings. Keep the 65,536-byte small-file threshold. The higher memory
cost produced no repeatable installation benefit.

### Grouped metadata checks

Disposable loopback helpers `330c7336` and `ef7596ab`. B grouped up to
1,024 metadata checks into one experimental request with ordered 16-bit
indexes. Content probes kept the 128-entry limit. The 16,000-file repeats
sent 128 requests in A and 16 in B. Each still read metadata for all 16,000
files. The incremental fixture changed 40 of 4,000 files. The Copy control
sent zero digest requests. Six alternating pairs per row with warm helpers;
all 48 independent inventory, type, link count, contents, mode, and timestamp
checks passed. Each Update review also checked all file actions and Quick
Mode counts. Times are median ms; savings are medians within pairs.

| Case | Compare A / B | Savings | Receipt A / B | Savings |
|---|---:|---:|---:|---:|
| Repeat pull | 469.06 / 462.28 | 1.96% | 529.23 / 532.69 | 0.18% |
| Repeat push | 473.32 / 486.45 | −2.27% | 540.54 / 552.91 | −2.67% |
| Incremental pull | 218.35 / 203.70 | 7.11% | 298.91 / 275.88 | 7.71% |
| Reviewed Copy push | 268.99 / 245.45 | 0.38% | 584.67 / 557.19 | −0.30% |

Fewer round trips did not produce repeatable gains on the intended
workload. Retain the 128-entry production request and engine-13 encoding.

### Reusing negative source metadata evidence

An isolated engine-13 build on the second Mac retained up to 1,024
plain regular-file stamps for the current source listing. The metadata
digest round accepted the shortcut only for an exact listed name and
version, and still checked the live name. Six alternating pairs per shape
compared 8,000 files over loopback SSH with Quick Mode and a matching
installed helper. All 36 reviews had the expected unique paths, decisions,
zero comparison data bytes, and independently checked contents and attributes.

| `user.whisk` placement | Baseline ms | Candidate ms | Paired savings |
|---|---:|---:|---:|
| Destination only | 429.305, 426.028, 418.170, 431.355, 417.800, 419.664 | 397.601, 409.453, 375.271, 382.522, 390.924, 384.718 | 7.86% |
| Both | 500.457, 484.703, 488.866, 498.688, 495.212, 484.467 | 490.084, 491.121, 496.376, 483.444, 512.128, 492.592 | −1.43% |
| Neither | 140.317, 152.980, 142.871, 147.839, 146.030, 150.515 | 145.990, 149.506, 139.890, 151.735, 151.752, 160.913 | −3.28% |

On the destination-only fixture the controller avoided all 8,000 metadata
reads and reduced lookups from 16,018 to 8,018. Peak controller memory
stayed below 8.49 MB. The elapsed saving fell short of 10%. Keep the
existing source checks without an extra stamp cache.

### Allocating comparison buffers on demand

An isolated engine-13 profiler resized each worker's digest buffer on the
first data read, capped at 262,144 bytes. The same 8,000-file fixture ran
six alternating pairs per shape on the second Mac. All 48 loopback SSH
reviews passed. Quick Mode skipped all data on the first three fixtures.
The fourth compared all 64,000 bytes per side. Times in ms:

| Attributes, comparison | Baseline | Candidate | Median paired savings |
|---|---|---|---:|
| Destination only, quick | 348.538, 348.809, 342.383, 352.064, 343.517, 347.457 | 349.048, 336.822, 360.507, 348.272, 423.787, 356.592 | −1.39% |
| Both, quick | 462.087, 447.151, 431.308, 450.585, 473.438, 527.924 | 468.389, 467.709, 452.873, 459.688, 442.883, 443.964 | −1.69% |
| Neither, quick | 150.618, 155.275, 154.416, 149.328, 158.601, 147.568 | 143.562, 147.942, 162.976, 159.337, 146.512, 149.094 | 1.83% |
| Neither, full | 261.070, 271.892, 302.001, 273.584, 273.665, 275.614 | 280.577, 284.151, 277.526, 276.592, 282.215, 277.695 | −2.11% |

Controller peaks stayed below 7.95 MB in both builds. The change saved
neither meaningful elapsed time nor resident memory. Keep the fixed buffer.

### Borrowing fields during remote record encoding

An isolated engine-13 build encoded the borrowed path and version directly
and decoded records of up to 256 bytes from a stack buffer. It retained the
heap fallback and the existing wire format. A byte-for-byte test covered
regular files, literal links, long paths, and truncated records. All 199
enabled library tests and 48 independent loopback checks passed. Each job
used a fresh login with a matching preinstalled helper (`9276a369` /
`37525bae`). Six alternating pairs per case. Median times in ms; savings
are the median percentage change within pairs.

| Case | Comparison A / B | Savings | Receipt A / B | Savings |
|---|---:|---:|---:|---:|
| 16,000 repeat pull | 522.68 / 501.98 | 3.96% | 586.37 / 564.63 | 3.07% |
| 16,000 repeat push | 465.60 / 467.53 | 0.19% | 520.36 / 535.80 | −1.72% |
| 4,000 incremental pull | 213.86 / 208.24 | 9.66% | 276.96 / 277.04 | 9.27% |
| 4,000 small Copy push | 119.14 / 116.93 | −0.36% | 479.52 / 489.86 | −1.08% |

Both repeat cases had 16,000 quick matches and 128 metadata requests.
Incremental Update had 3,960 matches and 32 requests. Comparison peak
memory stayed below 8.85 MB on the controller. The incremental receipt
medians differed by only 0.08 ms. Keep the shared record encoder.

### Scheduling remote probes by read length

Engine-13 release profiler on the second Mac. The candidate used four
workers for batches of at least 32 data reads when every requested range
was at most 1,048,576 bytes. The baseline applied that limit to the whole
file. Both sides used the same probe offsets and full reread policy. Each
build had its own matching helper and pinned loopback SSH connection.
Eight alternating pairs of Update reviews per shape, pull, Quick Mode off.
All 64 reviews matched the expected paths, actions, reasons, and byte
counts. Independent checks covered file lengths and both end markers on
both sides, plus all content of the equal-file controls.

| Shape | Baseline ms | Candidate ms | Median paired savings |
|---|---|---|---:|
| 2,048 head mismatches | 190.351, 65.311, 65.203, 64.851, 65.980, 65.817, 64.673, 65.386 | 182.898, 57.544, 57.430, 57.829, 57.574, 57.764, 58.681, 57.874 | 11.69% |
| 2,048 tail mismatches | 233.735, 102.104, 113.284, 164.011, 183.732, 179.021, 187.295, 152.883 | 261.819, 86.851, 87.156, 90.631, 128.019, 117.494, 138.474, 126.262 | 24.57% |
| 128 equal large files | 615.283, 248.134, 320.237, 241.396, 331.292, 406.593, 248.441, 246.971 | 617.033, 245.129, 246.252, 243.769, 245.716, 246.100, 525.049, 245.937 | 0.81% |
| 2,048 equal tiny files | 171.625, 79.105, 77.502, 76.900, 77.365, 78.303, 77.629, 76.200 | 186.694, 108.732, 77.793, 78.172, 77.025, 78.694, 77.619, 76.963 | −0.75% |

The head and equal large files had length 2,097,152 bytes, the tail files
16,777,216 bytes, and the tiny files eight bytes. Large files had markers
at each end and a zero-filled gap. Physical allocation was not measured on
loopback. Controller peak stayed below 8.75 MB. Peer memory was unavailable.

**Physical Thunderbolt.** Two Apple silicon Macs, pinned SSH login, verified
TLS route, instrumented release builds from the modified `870e77d` tree.
Helper SHA-256 prefixes `85516f4f` (baseline) and `d4392fd4` (candidate).
Read-only Update reviews with Quick Mode off, eight alternating pairs per
direction and shape. Each arm reused the same fixtures with no cache flush.
Elapsed time runs through return of the review. There was no approval,
transfer, receipt, or optional execution reread. The harness checked both
inventories and markers before and after, including the entire equal-file
control. All 128 reviews returned the expected ordered paths, reasons,
actions, and per-file and total read counts.

| Review | Baseline ms | Candidate ms | Median paired savings |
|---|---|---|---:|
| Pull head | 1160.62, 378.36, 943.16, 340.29, 366.87, 367.96, 337.75, 377.32 | 497.09, 298.06, 293.87, 281.79, 305.63, 335.27, 266.43, 295.92 | 21.17% |
| Pull tail | 2056.97, 592.83, 606.89, 636.50, 633.63, 664.52, 641.88, 663.47 | 409.04, 394.94, 404.60, 388.35, 1019.95, 428.61, 435.38, 428.28 | 34.41% |
| Pull tiny | 499.56, 467.18, 391.85, 409.71, 432.08, 465.30, 446.69, 477.50 | 461.04, 446.18, 431.12, 412.52, 476.76, 467.99, 447.13, 1144.42 | −0.63% |
| Pull equal | 213.41, 183.82, 178.91, 180.11, 202.14, 218.31, 182.64, 181.61 | 187.38, 191.36, 191.64, 183.38, 185.90, 180.89, 178.59, 234.63 | 0.20% |
| Push head | 611.23, 625.98, 453.94, 458.99, 461.62, 518.31, 1128.69, 521.44 | 739.41, 380.77, 366.52, 369.15, 456.36, 469.09, 432.30, 426.17 | 18.76% |
| Push tail | 823.01, 808.25, 1439.66, 742.13, 790.70, 1329.36, 649.04, 691.16 | 600.32, 599.67, 608.92, 617.10, 619.14, 614.35, 502.91, 501.92 | 26.43% |
| Push tiny | 553.17, 518.06, 1087.34, 463.37, 536.67, 517.71, 538.22, 514.97 | 511.17, 509.97, 524.70, 545.74, 555.95, 511.20, 706.75, 738.63 | −1.17% |
| Push equal | 228.70, 273.47, 209.05, 200.06, 243.83, 179.67, 204.85, 637.78 | 214.89, 199.62, 214.13, 280.19, 212.41, 208.00, 210.50, 263.49 | 1.80% |

Head, tail, and tiny reviews each contained 8,192 files. Equal large
reviews contained 192. File lengths matched the loopback test. Both sides
recorded 64, 128, 128, and 6 `HASH` requests respectively. The first two
counts confirm retirement before the metadata round. Peak memory across
the trials was 12.93/12.78 MB on the controller and 12.17/12.29 MB on
the peer (baseline/candidate). The local APFS fixture allocated about
95 GB, including most of the gaps. Free space fell to about 10 GB during
the trial and returned to 105 GB after cleanup. Budget the full logical
size and check the reserve during creation on both hosts.

**Mixed Update reviews.** Same physical route and review settings. The
baseline (`4979e4ca`) used file length and the candidate (`08d21565`)
used requested range length. Each 128-file group of the 8,192-file mix
contained 32 tail mismatches, 63 head mismatches, one equal large file,
and 32 tiny matches. In the 2,048-file control each group had four equal
large files and 124 tiny matches. Both endpoints counted 152 `HASH`
requests for the mix and 48 for the control. The controller peaked at
13.06/13.09 MB and the peer at 12.12/12.83 MB. All 64 reviews passed the
same per-row, total, and inventory checks. In both directions an extra
review cancelled inside a parallel head probe and a fresh review succeeded.

| Review | Baseline ms | Candidate ms | Median paired savings |
|---|---|---|---:|
| Pull mix | 812.95, 456.53, 451.33, 448.74, 440.23, 447.17, 442.26, 464.79 | 377.94, 368.48, 379.01, 379.07, 1380.14, 400.07, 383.07, 381.04 | 15.77% |
| Push mix | 460.39, 453.10, 435.16, 448.40, 437.24, 446.24, 434.25, 446.87 | 403.75, 431.96, 1288.75, 431.58, 422.70, 433.57, 415.82, 429.26 | 3.85% |
| Pull control | 227.91, 207.73, 203.88, 981.67, 249.80, 213.89, 202.30, 203.34 | 207.05, 202.68, 198.47, 190.83, 205.10, 195.07, 191.93, 188.98 | 7.93% |
| Push control | 1048.29, 243.27, 231.17, 234.31, 232.11, 230.91, 225.67, 236.17 | 250.85, 241.36, 226.75, 235.51, 230.76, 239.04, 232.32, 235.90 | 0.35% |

The targeted head and tail workloads passed the adoption threshold on both
routes. Mixed push missed 10%. Each mixed batch still has a large full
read alongside 32 short tail probes in the second round.

**Rejected grouping by number of rounds.** On the same two physical
machines, compare the range scheduler (`8550f5eb`) to a stable sort of
content candidates within each 1,024-row window (`b54179bc`). The sort
put files with one, two, or three possible reads together. Same mixed
and equal-content fixtures plus 8,192 equal tiny files. All 96 read-only
reviews passed the row, order, byte count, and fixture checks. Cancellation
in a head probe and a fresh comparison passed on push and pull. Controller
peaks were 13.22/13.34 MB, peer peaks 12.98/12.93 MB. The sort reduced
`HASH` requests from 152 to 136 on the mix and 48 to 34 on the control;
tiny stayed at 128. Mixed review savings missed 10% in both directions.
Keep the original order when forming batches.

| Review | Range scheduler ms | Grouped ms | Median paired savings |
|---|---|---|---:|
| Pull mix | 630.40, 395.84, 375.34, 383.66, 380.40, 397.96, 360.18, 378.78 | 337.48, 355.70, 341.53, 351.05, 1256.27, 356.84, 348.26, 357.86 | 8.75% |
| Push mix | 439.64, 1159.33, 451.58, 434.97, 432.10, 435.86, 463.58, 423.30 | 398.43, 401.02, 406.78, 400.97, 401.37, 421.50, 410.31, 1263.76 | 8.60% |
| Pull control | 192.51, 188.66, 190.13, 184.37, 186.24, 228.13, 183.50, 182.24 | 181.04, 186.73, 181.12, 181.73, 182.86, 847.50, 181.14, 182.58 | 1.36% |
| Push control | 227.17, 216.03, 214.31, 212.62, 222.30, 225.62, 220.88, 996.89 | 219.52, 215.39, 221.25, 212.24, 222.20, 208.35, 218.20, 221.78 | 0.75% |
| Pull tiny | 380.78, 365.79, 357.33, 372.15, 1306.09, 376.83, 357.90, 373.82 | 375.57, 387.02, 372.19, 375.59, 370.06, 367.23, 385.29, 369.71 | 0.09% |
| Push tiny | 477.47, 451.82, 440.38, 440.32, 440.49, 444.10, 441.65, 438.69 | 442.81, 439.39, 437.57, 440.26, 1265.43, 443.52, 462.16, 443.45 | 0.07% |

**Second Mac regression checks.** With range scheduling, 249 Rust tests
passed across the library, approved Copy, approved sync, and comparison
suites. Strict profiling Clippy, private SSH push and pull, JSON, the SSH CLI,
the APFS image tests, and the separate full-volume upload passed. The Swift
release suite passed 202 tests with 13 environment skips. The 2,048-file
workspace test observed initial progress at 15.2 ms, streaming bytes at
72.5 ms, receipt at 214.7 ms, and refreshed listing at 238.1 ms. Loopback
push/pull cleanup after 2,048 private files took 57.6/43.3 ms.

Local release cancellation samples after staging, in ms. All 21 source
and cleanup checks passed. The largest case exceeds the 250 ms target.

| Private files | Samples | Median |
|---:|---|---:|
| 128 | 6.208, 5.118, 5.023 | 5.118 |
| 256 | 5.188, 5.211, 5.004 | 5.188 |
| 512 | 9.920, 9.985, 10.320 | 9.985 |
| 1,024 | 19.744, 19.182, 19.115 | 19.182 |
| 2,048 | 39.702, 25.749, 31.540 | 31.540 |
| 8,192 | 142.712, 106.474, 110.493 | 110.493 |
| 32,768 | 454.092, 478.103, 452.923 | 454.092 |

**Packaged range scheduling.** PairSync `2803d8a` and Whisk `870e77d`,
both modified, 0.16.0-dev (25d1), `pairsync/0.4.0/engine-13`. SHA-256:

- PairSync executable: `e6fa7d162ef5ab711ffa914360ef78321d1d513d249e57def853eeea6a50ce7f`.
- Bundled helper and both installed helpers: `7f1f07be393deb153e17892619f44e452fe74f03895ccd4269a50bb7bfda393f`.
- C header: `0d4806162aac36cb0f596482f49f08fbce464b13c0c223a9bd22556c11b7e070`.

The ad hoc signature passed strict verification. All 90 Rust, Swift, and
header files in the check matched their initial hashes after both physical
suites. The original controller passed 11 tests in 24.23 s. The second
passed 11 in 27.30 s from its ordinary SSH shell. The reverse-controller
40-file Thunderbolt check passed independent inventory and byte checks
after push and pull. Through receipt: 0.452/0.336 s. Quick Mode on/off:
0.226/0.214 s after push and 0.231/0.223 s after pull.

On the original Mac the Swift release suite passed 202 tests with 13
environment skips. The 2,048-file SSH workspace job showed first progress
at 12.5 ms and streaming bytes at 83.8 ms, reached receipt at 319.7 ms,
and refreshed at 348.3 ms. Push/pull cleanup took 74.5/67.0 ms after
2,048 staged files. Both APFS image tests and SSH exhaustion passed.

The physical 20,000-file push with optional rereads off reached review
at 0.193 s, streaming at 0.208 s, receipt at 1.876 s, and inspection at
2.019 s. Independent verification took 0.341 s. Clean reviews took 0.474
and 0.521 s. The edited review found four changes in 0.517 s. Filter times
were 0.51, 0.50, and 0.56 ms. Copy never uses the review probe scheduler;
this sample checks the packaged transfer path.

**4 GB mixed streaming Copy.** Same signed helper before and after, pinned
login, physical Thunderbolt, 20,000 files of distinct generated content as
in the [mixed fixture](#whisk-04-reviewed-engine-physical-thunderbolt).
Three fresh destinations per direction. Independent inventory and SHA-256
passed for every receiver. Optional rereads off. Times in seconds; total
includes receipt and process exit. The two read-only comparisons follow
the independent check. All 12 returned the expected decisions and read totals.

| Direction | Through exit | Independent check | Quick Mode on | Quick Mode off |
|---|---|---|---|---|
| Push | 4.7263, 4.7024, 4.7477 | 1.777, 2.073, 1.937 | 1.633, 0.814, 0.736 | 1.920, 2.771, 1.598 |
| Pull | 5.5176, 4.8705, 4.7761 | 2.234, 2.206, 2.933 | 0.767, 0.771, 0.671 | 3.004, 2.649, 1.484 |

Median logical throughput was 0.846 GB/s push and 0.821 GB/s pull.
Both remain below the 2.5 GB/s mixed target.

**400 GB streaming push.** One connected transfer with the signed
`7f1f07be…` helper, verified before and after. Five APFS seeds supplied
shared source prefixes for 2,000 distinct 200 MB files with unique final
4,096-byte blocks. Optional rereads off. Approval took 0.1410 s. The
controller observed streaming at 0.1440 s, checking at 139.4430 s,
publication at 139.4832 s, and verification at 139.4922 s. Through receipt
and exit: **139.6420 s (2.864 GB/s)**. Bridge counters covered the payload.
Receiver inventory and per-file SHA-256 passed in another 165.615 s,
305.257 s combined. This warm upload missed the 4 GB/s target.

**400 GB reference workload.** The same signed helper, checked before and
after, also ran ordinary reviewed Copy with the engine-9 fixture shape:
200 files of 2 GB each, backed by four APFS seeds. Review took 0.1788 s.
The controller observed staging at 0.1848 s, publication at 203.4027 s,
and verification at 203.4770 s. Through receipt and exit: **203.6276 s
(1.964 GB/s)**. Bridge byte counts covered the payload. The separate
inventory and SHA-256 pass took 164.896 s, for 368.524 s combined. This
single connected upload did not reproduce the historical 85.7886 s. Host
load and cache state were uncontrolled. Neither the file size nor the
streaming path can be isolated as the cause from these two runs.

### Local APFS probe scheduling

Separate experiment on the second Mac, modified `870e77d`, same file
contents and lengths as the loopback probe test. Fresh local fixtures,
release profiler, Quick Mode off, read-only Update, eight alternating pairs
per shape. The candidate let four comparison workers start the probes on
large files, then took one shared lock per window around each full source
and destination read above 1,048,576 bytes. The baseline kept those files
entirely serial. All 64 reviews passed the expected action, reason, path,
and total read checks. The harness verified both file lengths and end
markers, plus every byte on the equal large controls.

| Shape | Baseline ms | Candidate ms | Median paired savings |
|---|---|---|---:|
| 2,048 head | 61.220, 59.710, 71.397, 59.840, 61.407, 86.009, 63.326, 66.331 | 32.075, 38.849, 32.135, 36.035, 32.073, 36.845, 36.713, 34.428 | 47.69% |
| 2,048 tail | 99.984, 79.652, 91.159, 67.126, 83.348, 99.389, 95.347, 75.451 | 43.624, 38.804, 38.682, 35.955, 33.704, 33.724, 58.557, 39.350 | 53.83% |
| 128 equal large | 436.326, 937.734, 314.514, 605.485, 599.649, 408.919, 378.517, 484.045 | 908.105, 311.354, 909.326, 904.480, 833.286, 781.832, 427.670, 452.385 | −44.17% |
| 2,048 equal tiny | 58.510, 41.372, 40.443, 41.677, 40.132, 43.108, 42.274, 39.183 | 37.495, 41.056, 40.102, 40.223, 40.755, 42.868, 41.861, 40.804 | 0.80% |

Peak memory reached 8.27 MB on the baseline and 8.31 MB on the candidate.
The large equal-file control failed the 5% limit. Reject the lock-only
candidate. Remote comparison separates probe and whole-file rounds
and needs no shared whole-file lock.

**Repeat on the original Mac.** Same candidate, ten alternating pairs
per shape, one fixture per shape, no cache flush. Mixed groups of 128
contained 32 tail mismatches, 63 head mismatches, one equal large file,
and 32 tiny matches. All 100 reviews passed per-row and total read checks,
plus independent inventory and end-marker checks before and after. The
equal-file control failed again. Baseline and candidate peak memory
reached 8.24 and 9.14 MB.

| Shape | Baseline ms | Candidate ms | Median paired savings |
|---|---|---|---:|
| 2,048 head | 78.233, 79.176, 74.316, 84.391, 77.622, 80.480, 78.059, 80.990, 69.245, 87.016 | 46.745, 47.967, 45.925, 45.648, 45.794, 45.909, 45.993, 45.177, 41.288, 49.683 | 41.04% |
| 1,024 tail | 46.286, 43.707, 41.334, 44.395, 45.200, 44.046, 40.431, 45.768, 43.882, 44.617 | 23.623, 21.400, 21.360, 25.403, 25.815, 22.601, 25.392, 24.260, 24.563, 23.625 | 47.02% |
| 2,048 mixed | 105.725, 80.549, 84.572, 83.167, 82.586, 88.004, 78.119, 88.223, 87.185, 87.471 | 50.479, 50.228, 50.833, 50.874, 54.202, 55.495, 54.104, 53.704, 52.115, 49.893 | 38.98% |
| 128 equal large | 66.423, 270.152, 134.536, 59.331, 59.998, 63.280, 60.473, 56.960, 61.322, 60.567 | 65.719, 302.855, 64.975, 67.825, 65.153, 66.630, 65.290, 64.424, 65.769, 68.801 | −8.28% |
| 2,048 equal tiny | 52.669, 51.078, 55.603, 55.409, 48.034, 51.825, 48.513, 55.130, 52.955, 57.762 | 60.188, 50.697, 60.355, 53.445, 52.291, 51.584, 54.828, 55.968, 55.752, 54.165 | −3.40% |

**Defer unopened pairs during a full read.** A separate candidate kept the
per-window lock for large reads. While a worker held it, other workers
left unopened large pairs to the serial join. An already started probe
retained its pinned files through the decision. The same ten-pair test
on the original Mac passed all 100 checks. Peak memory was 8.06/9.27 MB.

| Shape | Baseline ms | Candidate ms | Median paired savings |
|---|---|---|---:|
| 2,048 head | 90.479, 84.969, 107.526, 100.882, 84.621, 108.953, 103.165, 107.842, 100.552, 475.056 | 49.572, 57.710, 56.127, 48.456, 57.824, 63.886, 63.959, 59.645, 51.837, 87.558 | 44.95% |
| 1,024 tail | 49.836, 33.953, 33.371, 38.414, 47.350, 42.795, 33.783, 34.505, 35.039, 40.331 | 25.335, 23.780, 26.127, 22.692, 26.501, 27.370, 24.190, 25.010, 26.395, 27.618 | 30.74% |
| 2,048 mixed | 113.081, 83.294, 83.497, 87.767, 82.487, 211.325, 101.290, 82.806, 103.824, 84.850 | 62.047, 61.954, 63.629, 63.865, 101.163, 127.423, 68.287, 109.514, 58.708, 56.859 | 29.91% |
| 128 equal large | 51.458, 55.162, 49.673, 48.438, 122.508, 90.047, 82.933, 64.668, 65.348, 55.594 | 50.687, 53.045, 51.656, 55.441, 386.175, 210.423, 63.864, 64.940, 73.105, 56.502 | −2.81% |
| 2,048 equal tiny | 62.940, 56.277, 69.060, 45.840, 54.568, 53.912, 55.907, 55.934, 61.781, 76.948 | 61.978, 54.295, 57.980, 64.178, 69.651, 59.096, 67.097, 55.907, 60.014, 60.395 | 0.79% |

The second Mac ran the same deferral policy on fresh local fixtures, eight
alternating pairs per shape. All 64 reviews and independent checks passed.
Peak memory was 8.23/8.36 MB. The equal large samples varied widely; the
paired median passed the control limit but gives no reliable speed estimate
for equal files.

| Shape | Baseline ms | Candidate ms | Median paired savings |
|---|---|---|---:|
| 2,048 head | 63.277, 61.919, 62.634, 61.241, 62.409, 61.234, 62.945, 62.106 | 33.928, 32.906, 37.613, 33.161, 34.231, 32.966, 33.735, 32.864 | 46.27% |
| 2,048 tail | 120.762, 69.986, 69.333, 90.715, 129.424, 69.492, 126.749, 77.441 | 52.428, 34.655, 51.557, 49.582, 46.429, 40.293, 44.483, 46.903 | 47.91% |
| 128 equal large | 327.556, 360.353, 464.144, 189.244, 396.730, 382.015, 351.884, 621.047 | 248.447, 220.430, 359.167, 457.525, 355.232, 268.262, 245.224, 255.010 | 26.96% |
| 2,048 equal tiny | 43.426, 42.695, 42.422, 42.535, 41.980, 39.013, 42.577, 42.668 | 55.949, 40.953, 43.238, 40.253, 42.331, 75.633, 43.065, 39.804 | −0.99% |

**Additional controls, original Mac.** Each file contained 2,097,152
bytes. The middle edit changed byte 1,048,576 (counting from zero). The
mixed control had one head mismatch per three equal files. The Quick Mode
edit changed the first block and advanced mtime by one nanosecond. All 100
reviews passed ordered path, action, reason, and read-count checks; both
trees passed independent checks before and after timing. Peak resident
memory was 8.06/8.21 MB. Times below include the review only.

| Shape | Baseline ms | Candidate ms | Median paired savings |
|---|---|---|---:|
| 256 middle edits | 108.635, 114.151, 113.371, 409.695, 224.238, 112.439, 110.687, 107.702, 110.155, 112.671 | 117.120, 112.313, 123.303, 270.161, 114.737, 116.276, 111.551, 114.072, 108.176, 113.139 | −0.60% |
| 256 mixed | 92.250, 89.266, 86.921, 84.402, 87.372, 89.027, 89.417, 89.572, 93.839, 83.326 | 91.426, 92.602, 89.910, 91.456, 89.544, 86.500, 86.364, 87.966, 89.107, 82.891 | 0.71% |
| 256 equal | 114.731, 108.850, 314.471, 119.053, 114.681, 115.460, 112.487, 111.909, 120.291, 122.346 | 103.469, 109.364, 297.432, 220.706, 111.533, 109.352, 110.499, 118.493, 113.309, 121.739 | 2.26% |
| 2,048 Quick matches | 49.657, 44.895, 48.458, 50.986, 50.265, 47.609, 51.449, 49.792, 51.054, 49.448 | 55.272, 47.499, 49.167, 51.103, 48.234, 50.524, 53.180, 48.706, 53.776, 49.539 | −2.41% |
| 2,048 Quick edits | 80.288, 72.434, 69.908, 83.397, 76.680, 78.961, 71.701, 77.293, 71.843, 76.044 | 61.976, 48.352, 48.037, 55.148, 44.997, 51.230, 51.488, 45.906, 51.110, 46.990 | 33.56% |

**Failure handling and repeat.** A deliberate failure while holding the
lock exposed an ambiguity in the prototype: it treated a poisoned lock
as busy. The corrected worker returns an error. The same injected test
passed, including contention with all large pairs deferred, exact ordered
results on a fresh review, cancellation during a large read, and a source
edit before descriptor and name validation. A separate ten-pair repeat
on the original Mac used 512 tail mismatches and 256 equal large files.
All 100 reviews passed; peak memory was 8.08/9.62 MB. The table includes
the slow first baseline trials.

| Shape | Baseline ms | Candidate ms | Median paired savings |
|---|---|---|---:|
| 2,048 head | 737.144, 120.246, 120.950, 115.704, 117.110, 116.982, 122.297, 124.104, 119.336, 120.942 | 54.786, 56.578, 52.866, 51.699, 52.780, 50.378, 59.080, 57.337, 56.325, 49.581 | 55.12% |
| 512 tail | 719.059, 34.178, 31.836, 30.777, 31.223, 33.756, 32.839, 34.823, 33.376, 32.024 | 17.907, 15.792, 14.675, 14.447, 17.911, 17.562, 15.076, 15.627, 16.642, 16.109 | 53.43% |
| 2,048 mixed | 799.550, 113.280, 109.227, 112.316, 119.648, 115.484, 122.896, 178.224, 292.681, 425.492 | 80.202, 83.225, 69.224, 68.160, 68.998, 73.323, 72.453, 74.840, 176.623, 125.711 | 40.35% |
| 256 equal large | 186.174, 180.156, 162.851, 132.098, 184.068, 127.341, 131.307, 397.919, 138.283, 123.980 | 176.691, 174.142, 138.005, 129.454, 136.434, 128.873, 379.978, 394.579, 136.605, 136.381 | 1.61% |
| 2,048 equal tiny | 56.897, 53.470, 54.364, 50.368, 50.548, 59.514, 56.117, 88.094, 52.047, 46.824 | 51.075, 48.539, 51.848, 56.553, 49.556, 48.726, 55.585, 88.478, 50.326, 53.492 | 2.63% |

**Decision:** use deferral for local APFS Update and Mirror. The three
series covered 364 reviews. The worst paired control regression was 2.81%.
The production comparator and planner matched the tested code after
formatting, except for a comment. A 64-pair test checks the ordered rows,
including matches, first-block differences, last-byte differences, and
metadata-only changes. It passed with both schedulers.

The first packaged build with local deferral used the ad hoc signed
`2447c1df7a2ac43e1a16a2a8cf962adc3a7f40a60f886a96e3f9b4383607e75d`
helper on both Macs. The application executable SHA-256 was
`fe4729f1d6bad890c803c5b15d19b134d981fa883650f8f62ad25cc66ed2da7e`.
All 90 checked source and header files retained their initial hashes.
Each Mac passed all 11 physical tests as controller, in 32.97 and
40.04 seconds. The separate reverse Rust check verified both inventories
and bytes. Quick/full comparison times were 241.84/220.26 ms and
236.66/225.25 ms for the two directions.

The second Mac passed 252 Rust tests across the library, approved Copy,
approved sync, and comparison suites. Nine opt-in checks were skipped.
Strict profiling Clippy passed. All 21 separate release cancellation
checks passed. Elapsed time includes cleanup and varied widely under
concurrent load. These Copy tests do not exercise the new comparison
policy.

| Private files | Cleanup samples (ms) | Median (ms) |
|---:|---|---:|
| 128 | 5.033, 5.826, 5.973 | 5.826 |
| 256 | 7.532, 8.405, 7.320 | 7.532 |
| 512 | 15.853, 14.878, 14.256 | 14.878 |
| 1,024 | 40.720, 31.896, 25.980 | 31.896 |
| 2,048 | 62.115, 65.871, 59.733 | 62.115 |
| 8,192 | 1960.687, 319.096, 290.522 | 319.096 |
| 32,768 | 2441.543, 1632.879, 3157.447 | 2441.543 |

In the same second-Mac build, reviewed SSH, JSON, standalone SSH, both
APFS image checks, and SSH disk exhaustion passed. Swift release: 202
passed, 13 environment skips. The streaming workspace observed progress
at 15.45 ms, bytes at 106.14 ms, receipt at 434.13 ms, and the refreshed
listing at 475.04 ms. Push/pull cancellation after 2,048 staged files
returned in 2.59/64.03 ms; cleanup was observed by 119.81/64.20 ms.
At zero staged files, the push returned in 0.54 ms, but cleanup was
observed only at 257.04 ms. The pull returned in 3.16 ms with cleanup
observed at 3.28 ms.

On the original Mac the corresponding Swift suite passed 202 tests with
13 environment skips. Workspace observations: first progress 12.82 ms,
copied bytes 113.89 ms, receipt 416.67 ms, and refresh 460.14 ms. Push
and pull cleanup after 2,048 private files was observed within 73.28 and
59.25 ms respectively. This measures application state, excluding rendering.

The connected physical push of 20,000 tiny files took 0.1481 s to review,
0.1633 s to start streaming, 2.2678 s to receipt, and 2.4637 s through
inspection. Independent verification added 0.5124 s. Fresh and repeat
comparisons of the unchanged trees took 0.4541 and 0.4639 s. The edited
review found all four changed rows in 0.4501 s.

**Comparison worker failure handling.** With both the local and remote
join loops, injecting an earlier error followed by a later panic caused
scope teardown to panic. The shared join routine passes both reproductions
and preserves the first error. A separate initial second-Mac library
run failed. The runner truncated the assertion while retaining the three
passing integration suites. The cause is unknown. With failure capture
corrected, each Mac passed five consecutive library runs, each with 188
tests and four opt-in skips. On the second Mac, 65 additional integration
tests and strict profiling Clippy passed. The separate release cleanup
checks all passed:

| Private files | Second Mac cleanup (ms) | Median (ms) |
|---:|---|---:|
| 128 | 6.210, 6.048, 7.185 | 6.210 |
| 256 | 6.023, 6.937, 6.699 | 6.699 |
| 512 | 13.256, 13.651, 13.210 | 13.256 |
| 1,024 | 25.049, 26.452, 26.280 | 26.280 |
| 2,048 | 50.715, 52.296, 52.411 | 52.296 |
| 8,192 | 208.013, 206.181, 210.025 | 208.013 |
| 32,768 | 895.166, 880.056, 1975.210 | 895.166 |

The second Mac's reviewed SSH, JSON, standalone SSH, APFS image, and
disk exhaustion suites passed with the shared join routine. The 90
source and header hashes matched the main checkout. Swift release:
202 passed and 13 environment skips. Workspace first progress, bytes,
receipt, and refresh were observed at 11.19, 99.53, 1167.79, and
1202.70 ms. Push/pull cleanup after 2,048 private files was observed
at 87.65/68.52 ms.

**Packaged check with the shared join routine.** PairSync 0.16.0-dev
build 25d1, Whisk 0.4.0, engine-13. Both installed helpers matched the
ad hoc signed development bundle. The strict signature check passed.
All 90 checked sources and headers retained their initial hashes.

| Artifact | SHA-256 |
|---|---|
| Helper | `327a973d483a845bf9f3354cb857407b8bc56f04c17c05cd49feb0adb5726a9e` |
| PairSync executable | `968b11197cc355dac96b0f5e8f28e52432203d7017de58727ee51fe7591f2785` |
| C header | `0d4806162aac36cb0f596482f49f08fbce464b13c0c223a9bd22556c11b7e070` |

On the original Mac 297 Rust tests passed in the captured top-level
suites with nine ignored. Both Clippy configurations, formatting, rustdoc,
Linux checks for both architectures, CLI and examples, JSON, SSH, and
standalone Mac tests passed. PairSync release passed 202 tests with 13
environment skips, plus separate APFS image and SSH exhaustion checks.
First workspace progress, bytes, receipt, and refresh were observed at
15.44, 99.16, 406.75, and 448.38 ms. Push/pull cleanup after 2,048 private
files was observed at 87.77/70.04 ms.

Both controllers passed all 11 physical tests in 24.73/27.14 s. With
the second Mac controlling a separate 40-file Thunderbolt check, push
and pull took 0.4613/0.3480 s. Both receiver inventories and bytes passed
independent checks. Quick/full reviews took 468.91/207.75 ms after the
push and 218.67/214.88 ms after the pull.

The connected 20,000-file push with optional rereads off reached review
at 0.1377 s, streaming at 0.1508 s, receipt at 2.1326 s, and inspection at
2.3100 s. Independent verification added 0.4435 s. Clean comparisons took
0.4303 and 0.4354 s. The edited comparison found all four changed rows in
0.4549 s. These are single samples on shared Macs.

**4 GB mixed streaming Copy with `327a973d…`.** The same signed helper
matched before and after all three connected Thunderbolt round trips.
Fresh destination trees, 20,000 files with distinct generated content,
and optional engine rereads off. Independent inventory and SHA-256 passed
for every receiver. All 12 subsequent comparisons matched the expected
rows and read counts. Times in seconds.

| Direction | Through receipt and exit | Independent check | Quick Mode on | Quick Mode off |
|---|---|---|---|---|
| Push | 3.9629, 4.2344, 3.7519 | 2.112, 2.114, 2.172 | 0.692, 0.714, 0.730 | 1.509, 1.438, 1.516 |
| Pull | 4.3727, 3.5073, 3.6590 | 2.442, 2.442, 2.460 | 0.581, 0.550, 0.580 | 1.312, 1.276, 1.271 |

Median throughput was **1.009 GB/s push and 1.093 GB/s pull**. Both
directions missed the 2.5 GB/s target. Copy bypasses the comparison
scheduler. These runs cannot establish a scheduler speedup.

### Dense transfer queue timing

Instrumented engine-13 release helper
`a7cb68df1d2823632e2271734672c39816e86c6f029fc383172b562e4c6c41f8`,
matching on both Macs. One connected SSH login, verified physical
Thunderbolt, and streaming Copy with optional rereads off. Each 4 GB
fixture contained fresh random data, with either four 1 GB files or
twenty 200 MB files. Reuse the source for three round trips per shape,
with a fresh receiving folder every time. Pull immediately after checking
the push. Each endpoint processed exactly one extent per file and counted
4,000,000,000 bytes in the queue. Bridge counters covered the payload.
All 12 receiver inventories, file types, link counts, sizes, and SHA-256
checks passed. The separate check time includes remote scheduling on push.

| Files | Direction | Through receipt and exit (s) | Independent verification (s) | Median GB/s | Peak sender / receiver MB |
|---:|---|---|---|---:|---:|
| 4 | Push | 1.5266, 1.2897, 1.2566 | 1.4849, 1.4599, 1.4583 | 3.101 | 19.25 / 79.46 |
| 4 | Pull | 1.6891, 1.4922, 1.3695 | 1.6928, 1.6721, 1.6923 | 2.681 | 18.50 / 79.15 |
| 20 | Push | 1.2653, 1.2450, 1.2725 | 1.4727, 1.4813, 1.4842 | 3.161 | 19.32 / 79.76 |
| 20 | Pull | 1.4204, 1.3969, 1.3587 | 1.6753, 1.6684, 1.6678 | 2.863 | 18.76 / 79.27 |

Per-endpoint medians in ms. On the sender the producer reads the file
and the consumer sends encrypted bytes. On the receiver the producer
reads the encrypted stream and the consumer writes the file. The two
threads overlap. Waits measure an empty queue of free or ready blocks;
I/O time includes blocking inside the operation.

| Files | Direction | Endpoint | Read | Write | Wait for space | Wait for data | Elapsed in pipe |
|---:|---|---|---:|---:|---:|---:|---:|
| 4 | Push | Sender | 253.72 | 1052.75 | 790.53 | 2.32 | 1066.29 |
| 4 | Push | Receiver | 1057.14 | 374.43 | 0.00 | 710.82 | 1066.22 |
| 4 | Pull | Sender | 227.56 | 1190.43 | 961.78 | 0.41 | 1201.23 |
| 4 | Pull | Receiver | 1195.37 | 717.53 | 0.00 | 485.59 | 1205.13 |
| 20 | Push | Sender | 253.07 | 1047.21 | 753.73 | 2.86 | 1059.42 |
| 20 | Push | Receiver | 1045.89 | 357.87 | 0.00 | 680.23 | 1057.16 |
| 20 | Pull | Sender | 228.07 | 1206.98 | 945.04 | 1.78 | 1219.82 |
| 20 | Pull | Receiver | 1200.47 | 677.20 | 0.00 | 585.23 | 1215.85 |

The sender spent at most 5.36 ms waiting for file blocks in any run.
In two runs the receiver waited for a free block, for 10.66 and 160.75 ms.
Most time in the pipe overlapped the send and receive calls. These
timers cannot distinguish TLS processing, socket waits, and cable limits.
The samples do not establish sustained 400 GB or cold-storage rates.

**Vectored continuation writes.** In an isolated build, pass the one-byte
continuation marker and the following block to the TLS writer together.
Allow one additional byte in its buffer. Keep the same stream framing,
including a distinct stop marker for a truncated source. A used separate
writes (`a811d33e`), B used a vectored write (`0a9ae2af`). Same route,
verification, and timing boundaries as above. Two 1 GB or ten 200 MB files
of random content. Five alternating pairs per shape, each push followed by
a pull. All 40 transfers passed the independent inventory, link count, size,
SHA-256, interface, and payload byte checks. All 38,060 vectored writes
accepted the complete input on the first call.

| Files | Direction | A through exit (s) | B through exit (s) | Paired savings | Paired savings inside send |
|---:|---|---|---|---:|---:|
| 2 | Push | 0.9769, 0.6885, 0.6533, 0.6826, 0.6939 | 0.9480, 0.6744, 0.6766, 0.6649, 0.6505 | 2.60% | 1.85% |
| 2 | Pull | 0.8265, 0.8568, 0.8556, 0.8510, 0.8383 | 0.8193, 0.8504, 0.8096, 0.8603, 0.8392 | 0.74% | 0.79% |
| 10 | Push | 0.7030, 0.6613, 0.6828, 0.6592, 0.6592 | 0.9754, 0.6461, 0.8060, 0.7223, 0.7042 | −9.56% | 1.48% |
| 10 | Pull | 0.8481, 0.8356, 0.8516, 0.8302, 0.8748 | 0.8617, 0.8742, 0.8443, 0.8622, 0.7664 | −1.60% | −1.39% |

| Files | Direction | Median independent check A / B (s) | Sender peak A / B (MB) | Receiver peak A / B (MB) |
|---:|---|---:|---:|---:|
| 2 | Push | 0.7184 / 0.7197 | 19.20 / 19.20 | 77.32 / 77.32 |
| 2 | Pull | 0.7464 / 0.7339 | 18.43 / 18.46 | 77.97 / 77.97 |
| 10 | Push | 0.7174 / 0.7197 | 19.25 / 19.23 | 77.50 / 77.53 |
| 10 | Pull | 0.7434 / 0.7485 | 18.53 / 18.50 | 78.27 / 79.22 |

Reject the change. No shape saved 10%, and push time for 200 MB files
regressed 9.56%. Keep separate continuation writes.

**Thread CPU time during dense transfers.** A separate instrumented
release helper (`7fb8beb7`) retained the production framing and measured
`CLOCK_THREAD_CPUTIME_ID` around each read and write. Three round trips
per 2 GB shape, with the same checks as above. All 12 passed. The rate
through exit includes setup and the receipt. The rate in the sender's
pipe uses only the summed wall time inside the extent transfers.

| Files | Direction | Through exit (s) | Independent check (s) | Median GB/s through exit / in pipe | Peak sender / receiver MB |
|---:|---|---|---|---:|---:|
| 2 | Push | 1.0547, 0.6424, 0.6420 | 0.7151, 0.7178, 0.7177 | 3.113 / 4.591 | 19.15 / 77.32 |
| 2 | Pull | 0.7238, 0.7593, 0.7398 | 0.7007, 0.7038, 0.7030 | 2.703 / 4.628 | 18.45 / 78.05 |
| 10 | Push | 0.6925, 0.6739, 0.7150 | 0.7235, 0.7190, 0.7147 | 2.888 / 4.553 | 19.17 / 77.48 |
| 10 | Pull | 0.7669, 0.7283, 0.7871 | 0.6933, 0.6977, 0.7020 | 2.608 / 4.617 | 18.58 / 78.30 |

Medians in ms. Compute each CPU percentage per transfer before taking
the median. Sending includes the transport writes and receiving includes
the reads. Both include framing, TLS, and socket processing on that thread.

| Files | Direction | Send elapsed / CPU | CPU share | Receive elapsed / CPU | CPU share |
|---:|---|---:|---:|---:|---:|
| 2 | Push | 433.35 / 398.20 | 90.73% | 433.52 / 364.47 | 84.68% |
| 2 | Pull | 430.07 / 400.94 | 93.16% | 429.80 / 368.15 | 85.48% |
| 10 | Push | 435.76 / 395.43 | 91.48% | 429.18 / 363.28 | 85.01% |
| 10 | Pull | 429.91 / 398.42 | 92.33% | 428.73 / 369.19 | 86.13% |

The short sender intervals approached the historical 4.71 GB/s raw
TCP result on this bridge. That reference used a separate memory-only
test. The thread timers cannot isolate encryption cost or explain why
the longer transfers varied. Keep one encrypted stream.

### Sustained 400 GB transfer profile

One warm streaming push with instrumented release helper
`5c0769a9849278298e6ab197a5766f00a5eed908730629ba4c5785a64bf9e98b`
on both Macs. Connected login, verified Thunderbolt, production queue
sizes and framing, and optional engine rereads off. Five APFS seeds and
distinct final 4,096-byte blocks produced 2,000 files of 200 MB each.
The bridge byte counter covered the payload. Both endpoints counted
2,000 extents and exactly 400,000,000,000 bytes. The receiver made one
`LIST` request during review and issued 2,001 `DATA` requests for the
root and files. Both endpoints counted 35 `STAT` messages and zero
`HASH` messages. Peak sender and receiver memory: 19.96 and 81.12 MB.

Review took 0.2909 s. Streaming started at 0.2935 s, checking at 92.0944 s,
publication at 92.1214 s, and verification at 92.1304 s. The receipt arrived
at 92.1553 s. Launch through exit took **92.3095 s (4.333 GB/s)**.
Independent inventory, type, link count, size, mode, nanosecond modification
time, and SHA-256 checks passed in another 162.8156 s, including remote
scheduling. Combined time: 255.1251 s.

The producer and consumer run concurrently on each Mac. All times below
are seconds. Read and write CPU times are measured on the calling thread.

| Endpoint | Elapsed in pipe | Read elapsed / CPU | Write elapsed / CPU | Wait for space | Wait for data |
|---|---:|---:|---:|---:|---:|
| Sender | 91.516 | 37.438 / 31.279 | 88.879 / 80.279 | 50.345 | 2.041 |
| Receiver | 91.027 | 89.797 / 72.325 | 31.407 / 25.381 | 0.196 | 59.432 |

Each interval covers 100 consecutive files. These are sums of time in
the extent transfers, excluding the gaps between files.

| Logical range (GB) | Sender (s per 20 GB) | Receiver (s per 20 GB) |
|---|---|---|
| 0–100 | 5.440, 4.249, 4.242, 4.246, 4.246 | 5.408, 4.224, 4.226, 4.232, 4.234 |
| 100–200 | 4.320, 4.283, 4.479, 5.632, 5.678 | 4.293, 4.255, 4.461, 5.589, 5.639 |
| 200–300 | 5.641, 4.980, 4.246, 4.274, 4.303 | 5.602, 4.948, 4.228, 4.245, 4.283 |
| 300–400 | 4.256, 4.242, 4.248, 4.245, 4.264 | 4.239, 4.225, 4.227, 4.225, 4.243 |

During the slowdown from 160 to 220 GB, sender CPU time inside the
send calls averaged 5.149 s per 20 GB, versus 3.787 s from 20 to 160 GB
and 3.822 s from 240 to 400 GB. Receiver CPU time inside the receive calls
averaged 3.595, 3.598, and 3.571 s respectively. During the slowdown the
receiver never waited for a free block. The sender waited just 0.046 s
per 20 GB for file data. Keep the current cache and queue settings. These
measurements do not identify the cause of the higher sender CPU time.
This one instrumented run met the warm target. Cold transfers, reverse
capacity, and repeatability remain open.

**Signed development helper.** A separate connected push used the
release test controller and the signed engine-13 peer from PairSync
0.16.0-dev build 25d1. The bundled helper and both installed copies
matched SHA-256 `327a973d483a845bf9f3354cb857407b8bc56f04c17c05cd49feb0adb5726a9e`
before and after. The same warm fixture shape used fresh seeds and a
fresh destination. Optional engine rereads were off. Interface counters
covered the 400 GB payload. Times from review start in seconds:

| Approval | Streaming | Checking | Publication | Verification | Receipt |
|---:|---:|---:|---:|---:|---:|
| 0.1899 | 0.192965 | 90.575816 | 90.678040 | 90.687066 | 90.711039 |

Process launch through exit took **90.9139 s (4.400 GB/s)**. Independent
receiver inventory, type, link count, size, mode, nanosecond modification
time, and SHA-256 passed in another **182.993 s**, including scheduling,
for **273.907 s combined**. This run used a separate metadata check
alongside the driver. The signed run had no queue instrumentation or
peak memory samples.

Both uploads exceeded 4 GB/s on a warm source. These are individual
samples on shared Macs. They do not establish a speedup from a code
change, a cold-storage rate, a reverse rate, or time through a visible
PairSync refresh. The controller had about 104 GB free, insufficient
for 400 GB of unique source blocks or the reverse destination.

**Comparing warm 400 GB samples.** Each row used 2,000 files of 200 MB
with five shared APFS prefixes and distinct tails. The rate includes
receiver acknowledgment and process exit. Verification is timed separately.

| Build | Mode | Seconds | GB/s | Independent check (s) |
|---|---|---:|---:|---:|
| Engine-12, `fa6d0a83` | Reviewed | 208.554 | 1.918 | 263.310 |
| Engine-13, `0a157839` | Streaming | 171.986 | 2.326 | 189.101 |
| Engine-13, `327a973d` | Streaming | 90.914 | 4.400 | 182.993 |

The rows are individual runs with different helpers on shared machines.
The two lower rates came from different builds than the 4.400 GB/s sample.
These results establish the variation in observed throughput. They cannot
establish a regression, a sustained minimum, or the rate of a different
signed build. The 200-file, 2 GB-per-file runs are a separate workload.

**Independent verifier checks.** The benchmark driver accepted altered
permissions and a 1 ns modification time difference in the original dense
inventory test. It checks both fields against the source snapshot for
both reviewed 400 GB fixtures. Local tests rejected both changes, missing
and extra names, a changed size, an extra hard link, a literal link, and
a substituted folder. The three physical checks below scaled the payload
to ten files of 200 MB each. All inventory and SHA-256 checks passed.
Same connected route and signed helper `327a973d…`, one run per case.
These samples exercise the verifier only.

| 2 GB fixture | Through exit (s) | Independent check (s) |
|---|---:|---:|
| Four seeds, ordinary review | 0.9674 | 0.903 |
| Five seeds with distinct tails, ordinary review | 0.7228 | 0.847 |
| Five seeds with distinct tails, streaming | 0.7554 | 0.813 |

### Native review and browser

PairSync `2803d8a` and Whisk `870e77d` with working changes, release loopback
SSH, 2,048 files of 4,096 bytes, post-transfer rereads on. The workspace
observed first progress at 13.15 ms and receipt at 0.554 s. The matching
destination listing took 21.24 ms more, for 0.575 s in total. Five progress
samples. This measures model availability; onscreen frame timing requires
foreground automation.

The 10,000-file foreground filter test could accept the previous page
for four of nine queries because both counts reached the 256-row cap.
The test alternates partial and full pages and checks the leading count.
The isolated Swift fixture returned 109, 256, 10, 256, 1, 256, 19, 256,
and 1. The predicate rejected every preceding count, a longer number
with the expected suffix, and the loading label. These fixture checks
do not measure the window's response time.

**Foreground window checks.** The packaged app passed ordinary, large, and
streaming tests using individually signed copies with distinct preferences
domains. Each left the installed preferences, saved job locations, and
development bundle unchanged. With 10,000 files, the large review opened
in 604 ms. Nine searches returned the expected counts in a median 91 ms
and at most 95 ms. Cancellation preserved both folders and returned focus
to Sync. The live-log sync took 2,508 ms. In the separate streaming run,
Accessibility found “Copying while scanning” 391 ms after pressing Copy
in the confirmation sheet and the refreshed destination in 1,334 ms.
The test checked the receipt, names, contents, original siblings, and
cleared selection. The streaming label alone cannot establish the time
of the first visible progress frame.

Release PairSync `2803d8a` with working changes, local APFS, 32,768 files,
`PAIRSYNC_WIDE_PROFILE=1`. The five-sort median fell from 61.62 to 38.87 ms
for size, 10.96 to 3.82 ms for modification date, and 17.37 to 4.60 ms for
reverse Finder order. Listing took 218.85 and 228.43 ms respectively.
These are separate runs. Selection, visible ranges, and ties were checked.

With English localized matching, a common, last-file, and absent search
took 1.22, 97.14, and 90.87 ms. With conservative per-page trigram hints,
the same searches took 0.63, 0.74, and 0.17 ms. These exclude the 45 ms
typing delay and drawing. Non-ASCII and escaped paths always get a full
localized check. Filtering is display-only. The index costs 512 bytes per
256-row block in a multi-page review.

### Recovery and listing checks

Release build of PairSync `2803d8a` and Whisk `870e77d` with working
changes. The 91 Rust, Swift, and header files in the test snapshot matched
before and after the run. The signed bundled helper and both installed
copies matched `e87c0d0908ec439c2c63fe4dbffbec7f4fe027cb801a04c79c5c0e3570442f9c`.
Each controller passed all 11 physical tests. The reverse-controller
fixture independently checked the 129 files in each direction, including
bytes, file type, link count, permissions, and nanosecond timestamps.

The 20,000-file connected Thunderbolt streaming push with optional internal
rereads off reached review at 0.179 s, receipt at **2.161 s**, and inspection
at 2.410 s. Independent inventory and byte verification took another 0.835 s.
Two fresh comparisons found zero changes at 0.522 and 0.510 s. The edited
comparison found the two replacements and both parent changes at 0.495 s.
A separate run reached receipt at 1.991 s and verified independently in
0.778 s. Peer name resolution failed during that run's fixture cleanup.
The checked fixture was removed and the full suite repeated using the
verified bridge address with the pinned host identity.

Loopback SSH workspace sample, 2,048 files: first progress at 12.79 ms,
first copied bytes at 70.22 ms, receipt at 276.68 ms, and refreshed listing
at 302.82 ms. After cancellation with 2,048 files private, cleanup was
observed at 63.98 ms pushing and 64.03 ms pulling. The measurements exclude
foreground drawing and cannot predict cancellation time for larger trees.

**Interrupted scan display check.** With the same engine helper, the
release suite passed 203 enabled Swift tests, with 13 environment skips.
The streaming workspace reported progress at 12.74 ms, bytes at 70.63 ms,
receipt at 234.29 ms, and refresh at 257.95 ms. After 2,048 private files,
cleanup was observed at 63.53 ms on push and 52.28 ms on pull.
All 11 physical tests passed on the original controller. A separate
20,000-file sample during concurrent testing reached approval at 0.172 s,
receipt at 14.421 s, and inspection at 16.284 s. Independent checks took
another 0.748 s. Fresh comparisons took 1.699 and 3.080 s; the edited
comparison took 1.616 s and returned the expected four changes. The two
reverse Rust transfers and independent checks passed. The reverse Swift
suite hit its 150 s limit while creating the source fixture. Exclude that
suite from completed qualification.

### APFS metadata and flush probes

Development engine-12 on `870e77d` plus working changes, release, Apple silicon.
Run `cargo test --release --locked --features profile-sync --test apfs_profile -- --ignored --nocapture --test-threads=1`
inside the shared Ripsaw budget. Four passes alternate case order. Each pass
creates a fresh selected folder of 512 small named files, runs Copy through
receipt with content reread off, and immediately runs a warm Quick Mode Update
review. Every row converged. The probe separately checked all payloads and
added xattr values. Times are ms, in pass order, on a busy local disk.

| Extra source metadata | Copy | Repeat review |
|---|---|---|
| None | 246.684 / 97.719 / 113.235 / 462.115 | 16.249 / 17.269 / 21.593 / 40.124 |
| Ordinary attribute | 1724.914 / 108.322 / 296.662 / 478.695 | 27.779 / 32.254 / 42.976 / 28.513 |
| Quarantine | 316.273 / 127.579 / 230.748 / 279.988 | 28.752 / 24.497 / 42.295 / 39.178 |
| 4,096-byte resource fork | 313.651 / 184.793 / 361.198 / 208.752 | 28.772 / 33.780 / 57.163 / 51.245 |
| ACL | 306.971 / 3463.954 / 403.039 / 494.129 | 18.520 / 27.627 / 47.247 / 50.167 |
| All four | 661.436 / 552.076 / 371.913 / 376.714 | 57.389 / 53.627 / 68.680 / 84.219 |

Every source file carried `com.apple.provenance` and the clone counter was
zero in every case. This host supplied no untagged control. The large Copy
outliers preclude attributing a specific slowdown to an individual attribute.

The same probe on the second Mac supplied the untagged control. All 512
files cloned in every case, including the combined metadata case. Times in ms:

| Extra source metadata | Copy | Repeat review |
|---|---|---|
| None | 197.468 / 135.566 / 103.908 / 116.154 | 2.156 / 3.259 / 3.423 / 2.516 |
| Ordinary attribute | 123.855 / 143.635 / 126.836 / 149.578 | 38.313 / 39.956 / 38.294 / 36.585 |
| Quarantine | 124.676 / 127.151 / 128.954 / 126.127 | 32.669 / 39.928 / 38.117 / 37.762 |
| 4,096-byte resource fork | 145.276 / 144.356 / 139.637 / 142.538 | 36.511 / 41.428 / 36.202 / 38.792 |
| ACL | 118.874 / 155.050 / 127.098 / 128.059 | 22.779 / 22.982 / 24.082 / 20.925 |
| All four | 276.899 / 282.554 / 303.566 / 270.450 | 86.139 / 79.675 / 78.269 / 81.033 |

The plain and combined median reviews took 2.89 and 80.35 ms. Different
hosts and loads prevent isolating the elapsed cost of provenance itself.

The independent flush fixture writes 256 × 4,096 bytes, syncs the staged
directory, renames it, syncs the parent, and checks every payload. Median
time was 62.097 ms (85.654 / 91.343 / 38.539 / 36.497). Adding a sync per
file and `F_FULLFSYNC` on a common descriptor at both boundaries took
5942.083 ms (6498.135 / 5386.030 / 14839.684 / 2519.951). This measures
cost only. Darwin documents ordering for `F_BARRIERFSYNC` and device cache
flushing for `F_FULLFSYNC`. Neither establishes power-loss recovery across
all devices. The production completion contract remains unchanged.

### Selected folder publication trials

Release engine-12, local APFS, four roots sharing 4,096 eight-byte files,
fresh inputs, warm filesystem, alternating trials through receipt, verification
off, independent destination inventory and byte checks. First series on a busy
disk (`870e77d` plus working changes): per-entry 885.92 / 2386.41 / 997.56 /
1970.84 / 1115.97 ms; independent roots 2401.60 / 871.97 / 1513.88 / 1850.34 /
1795.26 ms. One-root control: 635.54 / 454.74 / 1649.48 / 812.62 / 432.38 vs.
1661.31 / 1878.49 / 769.15 / 1287.41 / 499.75 ms. Publication alone fell
from 505.84 to 11.19 ms at the median. Installation ranged from 238 to
2101 ms. Both elapsed-time gates failed in this series.

Confirmation: Ripsaw reserved the pool for six alternating pairs. Same
source snapshot with the eligibility condition restricted to one selection
in A and up to 128 in B. Includes extra inventory checks for multiple roots.
Every trial independently checked file data and inventory. Times in ms:

| Workload | A | B | A / B median |
|---|---|---|---|
| Four roots | 601.50, 659.76, 677.86, 603.78, 652.00, 608.47 | 349.64, 287.12, 298.15, 344.81, 295.03, 334.44 | 630.24 / 316.30 |
| Single root | 350.00, 267.74, 327.59, 268.71, 329.44, 274.58 | 274.84, 326.30, 267.03, 332.71, 270.00, 319.37 | 301.09 / 297.11 |
| Incremental | 124.62, 131.32, 132.49, 118.86, 127.65, 125.27 | 140.13, 131.62, 139.23, 140.55, 117.54, 136.03 | 126.46 / 137.63 |

The incremental control missed the 5% threshold despite using identical
single-selection code. Eighteen additional alternating pairs under ordinary
shared scheduling used the same executables, fixture, and verification:

- A: 167.71, 146.81, 139.47, 148.87, 145.35, 142.18, 151.00, 146.88, 143.67, 155.13, 145.78, 148.54, 256.85, 145.28, 146.51, 133.66, 134.38, 152.78.
- B: 160.15, 205.76, 139.12, 146.86, 148.73, 150.17, 131.71, 141.77, 156.94, 143.37, 153.87, 157.44, 222.81, 142.63, 173.12, 139.82, 131.40, 146.00.

The additional medians were 146.66 / 147.80 ms (+0.8%), and all 24
incremental pairs gave 145.32 / 143.00 ms. Peak memory stayed below
9.90 MB in both builds. Keep independent folder publication for eligible
selections: 49.8% less median time in the isolated four-root test. The
benchmark excluded physical storage, other machines, and UI refresh.

### New folder beside a matching file

Release engine-12, `870e77d` plus working changes, shared local APFS, six
alternating pairs on fresh fixtures, optional rereads off. Each job selected
one new directory with 4,096 eight-byte files and one existing matching file.
A published per item, B landed the folder whole. Checks covered every name
and byte and the matching file's device, inode, and change time. Controls used
ordinary Copy and a 1% incremental Update. Times through receipt in ms:

| Workload | A | B | Median A / B | Paired savings |
|---|---|---|---|---:|
| Update | 1200.59, 1323.30, 1661.41, 950.93, 984.01, 1161.73 | 466.50, 419.99, 564.55, 425.56, 492.80, 496.11 | 1181.16 / 479.65 | 59.22% |
| Mirror | 1295.44, 1188.55, 1886.05, 1102.57, 876.97, 969.12 | 505.08, 397.64, 470.97, 441.07, 439.32, 518.40 | 1145.56 / 456.02 | 60.50% |
| Copy | 501.67, 507.16, 517.97, 640.65, 439.66, 1012.68 | 516.42, 419.79, 484.09, 581.74, 514.40, 466.35 | 512.57 / 499.25 | 7.87% |
| Incremental | 188.55, 220.30, 445.50, 246.78, 216.24, 190.06 | 235.33, 206.02, 567.62, 239.98, 199.92, 192.76 | 218.27 / 220.68 | 0.67% |

Publication medians fell from 595.57 to 5.65 ms for Update and 561.57 to
5.93 ms for Mirror. Peak memory stayed below 10.21 MB. Production limits the
exception to unchanged regular files. Each selected directory still needs
an absent target and owner write permission. The same limits on anchors,
deferred mutations, deletions, and hard links apply.

### Streaming folder Copy

Whisk `870e77d` plus engine-13 working changes, release build, December 21,
2026. A full Copy inventory and B streaming Copy use the same executable,
the same selected new root, and separate disposable destinations. Rereads
off. Each pair alternates order. Host contention varied. All times below
are milliseconds. Paired savings are the median of `100 × (1 − B/A)`.

**Physical Thunderbolt, initial implementation.** One pinned SSH login,
verified TLS, 4,800 eight-byte files under 96 packages of 10 groups of
five, or one package with a single group. Review and first send start at
the controller's comparison call. The receiver measures first private write
from execution on its own clock. Receipt includes validation, publication,
and reconciliation. A separate process checked every received name, type,
link count, size, and byte. Two earlier attempts failed in the verification
driver (queue timeout, then a shell argument error); neither contributed
timings. The successful run verified all 24 copies.

| Shape | Measure | Median A / B | Paired savings |
|---|---|---:|---:|
| Nested | Review | 940.10 / 154.12 | 82.43% |
| Nested | First send | 1507.93 / 224.51 | 85.18% |
| Nested | First write from receiver execution | 555.90 / 71.87 | 87.46% |
| Nested | Receipt | 3189.90 / 1314.88 | 53.21% |
| Flat | Review | 195.41 / 148.37 | 21.61% |
| Flat | First send | 252.57 / 174.05 | 30.11% |
| Flat | First write from receiver execution | 60.93 / 25.40 | 62.25% |
| Flat | Receipt | 894.44 / 877.45 | 1.89% |

Receipt samples, A then B, in pair order:

- Nested A: 3005.18, 4125.27, 2566.87, 3374.61, 2530.72, 3390.10.
- Nested B: 1840.27, 1326.75, 1285.93, 1298.19, 1303.01, 1474.04.
- Flat A: 948.31, 802.71, 841.95, 902.76, 886.11, 3080.45.
- Flat B: 881.41, 804.88, 840.06, 875.39, 879.51, 895.34.

Median of the higher endpoint peak was 11.83 / 11.82 MB nested and
11.62 / 10.78 MB flat. These trial binaries instrumented actual payload
calls. A separate checked `NEXT` / subsequent `LIST` overlap prototype
saved 29.78% in nested preparation and 13.56% through receipt, with flat
changes of −0.14% and −1.76%. Keep the ordinary review protocol simple.
Streaming needs only the initial parent pair before execution.

**Rejected synchronous wait.** On 2,048 eight-byte files, six alternating
pairs with one file per directory saved 37.84% locally, 58.72% on loopback
push, and 57.13% on pull to the first matching private file. Through receipt
the respective savings were 7.33%, 34.84%, and 34.46%. The three-directory
control regressed 12.40% through receipt on pull. Eighteen further control
pairs per route confirmed the cost:

| Route | First matching private file A / B | Receipt A / B | Paired receipt regression |
|---|---:|---:|---:|
| Local | 45.85 / 69.30 | 267.71 / 292.76 | 8.00% |
| Loopback push | 261.87 / 317.94 | 555.05 / 594.19 | 11.65% |
| Loopback pull | 244.23 / 283.26 | 554.94 / 631.81 | 9.79% |

Local journal setup alone rose from 0.32 to 32.42 ms; receiver setup on
pull rose from 0.55 to 26.67 ms.

**Overlapping reservation syncs.** A worker synced the flushed provisional
record and both directories during private staging. Each injected sync
failure blocked publication and left an empty recovery store. Local median
journal setup returned to 0.30 ms, but median time from execution to first
matching private bytes was still 12.36 / 32.86 ms. Ten alternating pairs
per route and shape, 2,048 files, same workload and verification:

| Route | Shape | First matching private file A / B | Receipt A / B | Paired receipt savings |
|---|---|---:|---:|---:|
| Local | Folders | 378.84 / 259.16 | 1162.39 / 1045.62 | 13.28% |
| Loopback push | Folders | 1663.14 / 527.12 | 2887.24 / 1798.05 | 46.36% |
| Loopback pull | Folders | 1563.37 / 539.45 | 2500.93 / 1502.13 | 41.47% |
| Local | Flat | 47.62 / 67.50 | 333.23 / 366.08 | −10.78% |
| Loopback push | Flat | 222.66 / 305.10 | 631.84 / 650.40 | −9.21% |
| Loopback pull | Flat | 242.05 / 287.60 | 575.80 / 620.21 | −14.98% |

Six physical Thunderbolt pairs per shape passed all 24 independent checks.
Nested first send fell from 1669.69 to 279.60 ms and first receiver write
from 645.84 to 119.09 ms. Flat first send fell from 248.32 to 174.54 ms
and first receiver write from 63.54 to 29.16 ms. Paired receipt savings
were 46.51% nested and 3.04% flat. Higher endpoint median peak memory
was 11.87 / 12.06 MB nested and 11.46 / 11.01 MB flat. Receipt samples:

- Nested A: 3063.40, 2905.22, 2814.72, 2726.04, 2841.76, 2977.47.
- Nested B: 1627.89, 1525.08, 1545.86, 1561.12, 1529.85, 1567.81.
- Flat A: 1072.21, 917.84, 970.80, 821.02, 812.89, 1121.62.
- Flat B: 830.64, 943.59, 816.15, 861.24, 936.51, 1022.05.

**One set of preparation barriers.** The private reservation is flushed
and checked before discovery. Recheck it before rewriting. Sync the
complete intent and both directories before activation, as in ordinary
Copy. All seven publication and receipt barriers apply. There is no
separate commitment of an incomplete inventory to stable storage.

Sixteen alternating pairs with a fresh disposable SSH master per copy
produced inconsistent wall times. First private bytes measured from
execution improved 46.99% locally, 64.58% on push, and 63.97% on pull.
Paired savings from comparison through receipt were 1.43%, −18.17%,
and 4.44%, respectively. Push median comparison alone varied from
189.45 to 226.87 ms. Keep this failed control separate.

Using the same pinned login throughout each route matches PairSync's
connected workflow. The helper stays installed. Each job still starts a
new helper process, compares fresh trees, and undergoes independent byte
and inventory validation. Twenty-four alternating pairs per route on the
2,048-file flat control, measured from comparison:

| Route | First private file A / B | Paired savings | Receipt A / B | Paired savings | Peak controller MB A / B |
|---|---:|---:|---:|---:|---:|
| Local | 51.74 / 40.85 | 20.08% | 287.37 / 265.82 | 7.14% | 9.41 / 9.40 |
| Loopback push | 127.04 / 114.25 | 17.35% | 478.07 / 418.67 | 1.58% | 8.11 / 7.91 |
| Loopback pull | 132.40 / 106.03 | 22.21% | 462.95 / 385.63 | 7.71% | 9.66 / 9.65 |

Eight more alternating pairs per route and shape used the same connected
setup and the checked-in profiling driver. With one file per folder,
paired first-file savings were 33.22% local, 77.19% push, and 78.09% pull.
Through receipt those savings were 13.03%, 47.28%, and 47.81%. Flat
receipt savings were −2.25%, 1.29%, and 6.38%.

Six physical pairs per shape with one set of preparation barriers passed
all 24 independent checks. These measurements precede the additional
single-root descendant check after activation.

| Shape | First send A / B | First write A / B | Receipt A / B | Paired receipt savings | Higher endpoint peak MB A / B |
|---|---:|---:|---:|---:|---:|
| Nested | 1290.78 / 178.62 | 503.75 / 14.02 | 2893.80 / 2001.71 | 39.14% | 11.77 / 12.02 |
| Flat | 239.32 / 166.67 | 57.50 / 11.17 | 1151.68 / 1103.97 | 1.47% | 11.68 / 10.96 |

- Nested A: 2512.25, 3275.35, 2357.35, 2337.11, 3751.63, 5238.41.
- Nested B: 1581.55, 1622.48, 1799.01, 2801.37, 2204.41, 2341.01.
- Flat A: 995.29, 1038.06, 1239.76, 1246.23, 1119.16, 1184.20.
- Flat B: 994.70, 954.86, 1077.05, 1278.59, 1130.88, 1150.10.

### Streaming after the safety review

Both arms include the complete descendant check after activation, including
for a single selected folder. The streaming worker also hands off the first
payload after a full page of directories. Release profiler, ten alternating
pairs per shape per route, 2,048 eight-byte files, connected loopback where
applicable, optional rereads off. All 120 destination inventories and byte
checks passed. Times in ms start at comparison. Each A / B cell contains
the ordinary and streaming medians. Percentages use the median of the
per-pair savings. Peak memory covers the controller only.

| Route | Shape | First matching private file A / B | Paired savings | Receipt A / B | Paired savings | Peak MB A / B |
|---|---|---:|---:|---:|---:|---:|
| Local | Folders | 399.80 / 258.72 | 36.53% | 1283.35 / 1212.83 | 9.17% | 11.26 / 11.17 |
| Loopback push | Folders | 916.03 / 235.06 | 73.08% | 1755.85 / 1020.27 | 39.22% | 8.44 / 8.69 |
| Loopback pull | Folders | 1310.42 / 349.86 | 73.64% | 2623.70 / 1581.31 | 37.68% | 11.54 / 11.54 |
| Local | Flat | 40.40 / 33.44 | 23.12% | 233.95 / 230.18 | −0.20% | 9.43 / 9.45 |
| Loopback push | Flat | 71.57 / 55.84 | 19.93% | 270.02 / 263.20 | 3.01% | 8.08 / 7.93 |
| Loopback pull | Flat | 89.57 / 73.41 | 20.77% | 379.55 / 360.43 | 4.31% | 9.68 / 9.79 |

All first-file measurements exceeded the 10% improvement threshold. The
local folder receipt gain fell just short. All three flat receipt controls
stayed inside the 5% regression limit. With one file per folder, local
streaming spent median 166.84 ms validating, 167.01 ms sealing, and
177.20 ms in publication, including rechecking the sealed tree. With
three folders those phases took 16.65, 6.42, and 13.91 ms.

**Physical Thunderbolt.** Six alternating pairs per shape, 4,800 eight-byte
files, same release profiler and pinned connection for both arms. The
instrumented peer matched SHA-256
`96f1d6ee91d646ef8068cf1801dd683b500b177f9bcb65533f2ee62f0f7542f5`.
All 24 independent inventory and byte checks passed. First send starts at
comparison; first write uses the receiver's clock from execution. Times
in ms. Peak is the higher process peak per pair of endpoints.

| Shape | Review A / B | First send A / B | First write A / B | Receipt A / B | Paired receipt savings | Peak MB A / B |
|---|---:|---:|---:|---:|---:|---:|
| Nested | 808.53 / 152.37 | 1301.78 / 167.75 | 497.09 / 14.62 | 2640.80 / 1815.76 | 33.52% | 11.67 / 11.89 |
| Flat | 184.96 / 146.86 | 243.08 / 158.68 | 56.43 / 11.63 | 794.05 / 757.93 | 4.80% | 11.69 / 11.27 |

- Nested A: 2660.34, 2918.40, 2582.64, 2621.25, 2789.44, 2528.64.
- Nested B: 1546.81, 1717.75, 1913.77, 2653.19, 2915.16, 1386.65.
- Flat A: 818.34, 790.89, 786.85, 793.01, 795.09, 812.36.
- Flat B: 773.15, 749.80, 752.13, 763.73, 782.36, 750.86.

Two nested pairs reached receipt later with streaming. All six sent the
first payload sooner. Median nested receiver preflight fell from 69.70 to
0.69 ms, installation from 915.12 to 609.40 ms, and reconciliation from
211.95 to 196.51 ms. Validation, sealing, and publication took 166.17,
166.38, and 156.95 ms with streaming. These figures include the checks on
both sides of activation.

**Native progress and cancellation.** A release workspace run on 2,048
four-byte files in 32 folders observed first progress at 15.30 ms, the first
nonzero streaming sample at 209.15 ms, receipt at 645.56 ms, and usable
refresh at 704.63 ms. This measures workspace state, excluding rendering.
The release run with the local endpoint recheck and exact parent matching
observed the same events at 15.34, 191.84, 344.90, and 381.75 ms. The
packaged foreground test requires an unlocked desktop. The Accessibility
walk exhausted the interpreter stack, an iterative run timed out, and the
session was locked on the activation retry. The window harness checks for
a locked console before opening a fixture and visits each element once.
Visible frame timing remains open.

Two offscreen 920 × 520 point renders used PairSync's native workspace
with 64 folders of 128 distinct 4,096-byte files. The first revealed a
Copy result labeled as Sync. In the second, the streaming frame showed
2,305 scanned items, 9.0 MB, and 34.3 MB/s. The checking frame showed
8,257 items and 34 MB. The refreshed result read **Copy completed** and
**8,257 items copied**. Both panes, the progress details, and the recovery
button fit. A separate check read all 8,192 files on each side and verified
the unrelated destination sibling. These are layout and correctness checks.

For cancellation, run `PAIRSYNC_WORKSPACE_PROFILE=1 Scripts/test-remote.sh
-c release --filter RemoteTests.testStreamingDisconnectBeforeFinalListingPreservesBothSides`
from PairSync. Cancel after matching private bytes during a folder Copy with
a 64 MB sibling. Five disposable loopback SSH trials per direction, ms since
cancel:

| Direction | Native task returned | Private directory observed gone |
|---|---|---|
| Push | 0.89, 11.02, 0.74, 0.76, 1.08 | 16.22, 22.47, 16.00, 16.00, 12.87 |
| Pull | 1.87, 3.94, 9.17, 2.41, 4.59 | 2.03, 4.13, 11.38, 2.59, 6.05 |

The destination remained empty, the source stayed intact, and the pinned
login remained usable. The test can inspect both hosts' private names on
loopback. A disconnected push still leaves the app without receiver proof.
These trials do not bound cleanup after staging a large tree.

The build with parallel cleanup (`4a5337a1…`) also ran the same loopback
check after confirming that 2,048 preceding files existed privately. The
push returned in 0.60 ms and the private folder disappeared by 84.89 ms.
The pull returned in 63.47 ms with cleanup observed by 63.66 ms. In the
first-page controls the corresponding times were 2.18 / 17.44 ms for push
and 1.84 / 2.01 ms for pull. The workspace sample observed first progress
at 15.37 ms, nonzero bytes at 195.58 ms, receipt at 380.32 ms, and the
refreshed listing at 417.63 ms. These trials precede the per-removal
container checks.

With the per-removal checks, the second Mac's private loopback suite
completed 215 Swift tests with 13 environment skips and no failures. The
same source used an isolated build with the cached Sparkle framework.
Both local APFS image tests and the SSH full-disk test passed. The
physical external disk test was skipped. Workspace times were 14.25 ms
to first progress, 208.64 ms to nonzero bytes, 617.46 ms through receipt,
and 661.94 ms through listing refresh.

| Second Mac, loopback SSH | Prior private files | Task return, ms | Cleanup observed, ms |
|---|---:|---:|---:|
| Push | 0 | 1.89 | 13.16 |
| Pull | 0 | 1.73 | 1.93 |
| Push | 2,048 | 2.44 | 133.71 |
| Pull | 2,048 | 116.47 | 116.73 |

The original Mac ran the same 215 Swift tests, with the same 13 skips and
zero failures. First progress, nonzero bytes, receipt, and refresh were
observed at 12.55, 215.02, 388.61, and 432.35 ms. On loopback SSH, the
first-page push returned in 0.72 ms with cleanup observed by 13.85 ms.
The pull returned in 2.22 ms with cleanup observed by 2.39 ms. After 2,048
private files, the respective times were 1.60 / 85.09 ms on push and
72.57 / 72.73 ms on pull.

**Late local cancellation.** Cancel during streaming after counting the
specified number of private files. Another 256 files exist on the source.
Measure from the cancellation request through the interrupted return and
confirmed private cleanup. Independently check the empty destination and
recovery directory, and read every source file. All nine release trials
passed. Optional rereads off. The initial scratch test triggered on the
next discovery page. Reproduce with `cargo test --release --locked --test
approved_copy streaming_cancel_after_many_private_files -- --ignored
--nocapture`, which observes the last staged name and checks the count.

| Private files | Cleanup times, ms | Median, ms |
|---:|---|---:|
| 2,048 | 110.455, 116.056, 85.165 | 110.455 |
| 8,192 | 370.401, 342.938, 408.192 | 370.401 |
| 32,768 | 1535.385, 2008.234, 1716.558 | 1716.558 |

The checked-in test with serial cleanup passed all nine
independent checks. It timed 72.464, 67.237, and 68.174 ms at 2,048;
507.524, 285.148, and 278.641 ms at 8,192; and 1338.840, 1457.605, and
1600.114 ms at 32,768. Medians were 68.174, 285.148, and 1457.605 ms.

The latter two sizes exceed 250 ms. Cleanup checks each private version
before unlinking and removes directories only when empty. A cancellation
request alone cannot certify that this work succeeded.

**Parallel cleanup during discovery.** Local APFS, warm source, Whisk
`870e77d` with working changes, optional rereads off. Six alternating
AB/BA pairs per shape in an isolated release build. A removes files
serially. B uses the caller and up to three workers at 2,048 regular-file
records or more. Each worker claims one record from the shared reverse
iterator. Only the name and version in that record authorize an unlink.
Resolve hard-link groups first and wait for every worker before removing
directories. The success path starts no cleanup workers.

| Files at cancellation | Serial median, ms | Candidate median, ms | Median paired savings |
|---|---:|---:|---:|
| 256, serial control | 9.967 | 8.469 | 14.41% |
| 1,024, serial control | 44.843 | 44.191 | −4.73% |
| 2,048 | 83.460 | 59.598 | 26.89% |
| 4,096 nested | 190.168 | 147.681 | 23.34% |
| 8,192 | 343.641 | 246.891 | 30.99% |
| 32,768 | 1559.082 | 987.827 | 32.70% |

All 72 jobs returned interrupted with confirmed cleanup. Every original
file passed a separate byte check. The single process peaked at 27.74 MB
across both arms including fixture setup. The two serial controls give a
sense of run-to-run variation. For the nested case, stage 256 directories,
128 files in the first, then 32 per populated directory. A setup with 32
in the first directory handed off that partial page early and overshot
the test point by 32 files. That run failed the count assertion and is
excluded. The 250 ms goal remains open for large jobs.

Times in ms by pair, serial / candidate:

- 256: 10.301, 9.633, 8.435, 7.755, 22.816, 15.917 / 7.357, 7.351, 8.003, 13.764, 8.935, 16.303.
- 1,024: 42.399, 52.582, 53.009, 47.287, 35.672, 35.863 / 49.892, 43.741, 36.486, 48.175, 38.374, 44.640.
- 2,048: 78.297, 108.225, 74.700, 81.929, 107.854, 84.990 / 59.341, 56.859, 57.294, 92.889, 65.980, 59.854.
- 4,096: 165.195, 187.806, 192.529, 175.504, 202.307, 201.372 / 162.508, 126.282, 187.327, 128.979, 161.510, 133.851.
- 8,192: 346.177, 342.731, 407.884, 341.610, 344.550, 327.211 / 235.451, 237.883, 255.899, 296.149, 236.433, 260.666.
- 32,768: 1412.250, 1637.920, 1365.443, 1480.243, 1743.602, 1861.838 / 988.863, 934.378, 954.635, 986.790, 1184.467, 1125.360.

The initial prototype claimed whole pages of 128 records. Six alternating
pairs each at 2,048, 8,192, and 32,768 files saved 31.07%, 30.00%, and
33.48%. Serial / prototype medians in ms were 106.378 / 68.659,
418.722 / 303.212, and 1642.855 / 1084.894. Keep the shared iterator:
one decoded page, one record per worker in flight, and one stop point
when an unexpected version is found.

The retained code passed the nested cancellation, substituted file, and
unexpected alias checks. In a separate release run on the shared Mac the
three cleanup times per flat size were 75.108, 76.497, and 94.061 ms
at 2,048; 386.973, 680.892, and 355.576 ms at 8,192; and 1194.098,
1247.051, and 1423.079 ms at 32,768. All nine byte and cleanup checks
passed. The 8,192-file median exceeded 250 ms in this run.

**Per-removal container checks.** On the second Mac, an isolated release
build checked the recovery path, owner-only job directory, and private tree
before each removal. For each size, all three cancellations left the public
destination and recovery folder empty and preserved every source byte.
These are local filesystem tests on that Mac. The machines and loads differ
from the preceding measurements, so the times do not isolate the cost of
the additional checks.

| Private files | Cleanup times, ms | Median, ms |
|---|---|---:|
| 2,048 | 71.072, 66.802, 68.436 | 68.436 |
| 8,192 | 280.640, 280.112, 278.985 | 280.112 |
| 32,768 | 1155.845, 1157.332, 1183.893 | 1157.332 |

The original shared Mac also passed all nine checks with the per-removal
guards. Times in ms: 72.310, 88.775, 66.518 at 2,048; 279.581, 388.342,
1878.549 at 8,192; and 2503.066, 1344.413, 1237.787 at 32,768. The medians
were 72.310, 388.342, and 1344.413 ms. The long tail matters for the time
until the app can confirm cleanup.

**Rejected recovery path lookup.** A separate release experiment on the
second Mac replaced the recovery root's open, descriptor stat, and close with
`fstatat` using Darwin's `AT_SYMLINK_NOFOLLOW_ANY` and a directory identity
check. Six alternating pairs per size used the same file checks and cleanup
criteria. All 72 passed. The two serial sizes improved, but the 2,048-file
case regressed over 5%, and none of the parallel cases saved 10%. Retain
the open check, including its read-permission requirement.

| Private files | Original median, ms | Candidate median, ms | Median paired savings |
|---|---:|---:|---:|
| 256 | 16.26 | 13.71 | 13.20% |
| 1,024 | 64.98 | 54.23 | 15.88% |
| 2,048 | 63.69 | 69.08 | −7.17% |
| 4,096 nested | 156.63 | 146.96 | 7.89% |
| 8,192 | 283.73 | 305.70 | −3.98% |
| 32,768 | 1266.58 | 1270.43 | 1.34% |

**Cleanup worker count.** With all container checks enabled, the second
Mac ran six balanced permutations of three worker counts for each size.
All 108 cancellations passed the same cleanup and source byte checks.
At 256 and 1,024 files, four workers saved 50.92% and 63.74% against one.
Eight workers failed to improve on four consistently for larger sizes.
Each time is a median in ms. Worker counts include the caller.

| Private files | One | Two | Four | Eight |
|---|---:|---:|---:|---:|
| 256 | 11.032 | 8.366 | 5.558 | — |
| 1,024 | 60.134 | 33.085 | 20.480 | — |
| 2,048 | — | 64.048 | 40.904 | 35.032 |
| 4,096 nested | — | 145.882 | 114.025 | 104.671 |
| 8,192 | — | 193.512 | 119.465 | 125.798 |
| 32,768 | — | 961.778 | 565.192 | 606.612 |

**Starting four workers earlier.** A second run varied only the regular-file
count that triggers parallel cleanup. Each size ran ten alternating pairs
on the second Mac. All 140 cancellations passed. At 128, 2,048, and 4,096
files, both arms used the same worker count. The nested cases included
256 private directories. Positive savings mean less elapsed time.

| Private files | 2,048 threshold, ms | 256 threshold, ms | Median paired savings |
|---|---:|---:|---:|
| 128 | 5.300 | 5.737 | 1.31% |
| 256 | 12.387 | 6.648 | 48.78% |
| 512 | 23.831 | 11.273 | 54.21% |
| 1,024 | 49.346 | 25.870 | 47.31% |
| 1,536 nested | 90.111 | 56.287 | 36.67% |
| 2,048 | 49.153 | 49.172 | 1.12% |
| 4,096 nested | 122.742 | 124.066 | 0.31% |

The original Mac repeated the worker-count experiment with six balanced
rounds per shape. All 126 checks passed. The first two local drivers
stopped before timing because a source-edit anchor in the disposable test
was ambiguous. The corrected driver targets only the timed cancellation.

| Private files | One, ms | Two, ms | Four, ms | Eight, ms |
|---|---:|---:|---:|---:|
| 128 | 7.757 | 4.833 | 3.899 | — |
| 256 | 17.303 | 23.555 | 11.125 | — |
| 512 | 29.761 | 20.517 | 16.560 | — |
| 1,024 | 75.068 | 39.059 | 37.397 | — |
| 2,048 | — | 189.210 | 101.209 | 173.597 |
| 4,096 nested | — | 202.274 | 172.856 | 191.535 |
| 8,192 | — | 420.875 | 328.348 | 306.334 |

The original Mac also repeated the threshold experiment with 12 alternating
pairs per shape. All 168 checks passed. Both Macs cleared the 10% paired
savings target throughout the changed range, and no unchanged control
regressed by more than 2.54% on paired results. Use four workers starting
at 256 regular-file records. Only the original Mac tested parallel removal
at 128 files. Keep that size serial.

| Private files | 2,048 threshold, ms | 256 threshold, ms | Median paired savings |
|---|---:|---:|---:|
| 128 | 6.458 | 5.789 | 0.67% |
| 256 | 10.852 | 7.676 | 27.92% |
| 512 | 28.432 | 15.541 | 44.83% |
| 1,024 | 58.368 | 35.059 | 37.96% |
| 1,536 nested | 103.886 | 71.829 | 31.90% |
| 2,048 | 66.392 | 68.334 | −2.54% |
| 4,096 nested | 151.296 | 152.086 | 1.13% |

The release test at the selected threshold checked every source byte and
the empty destination and recovery directories after each cancellation.
All 42 cases passed. Median cleanup exceeded 250 ms at 8,192 files on the
original Mac and at 32,768 on both Macs. Times in ms:

| Private files | Original Mac | Second Mac |
|---|---|---|
| 128 | 5.559, 5.112, 5.315 | 5.856, 4.617, 4.882 |
| 256 | 7.864, 7.802, 7.447 | 5.746, 5.016, 5.581 |
| 512 | 16.199, 17.139, 16.933 | 9.561, 9.618, 10.091 |
| 1,024 | 31.174, 42.595, 39.333 | 20.612, 20.260, 20.396 |
| 2,048 | 79.171, 77.408, 83.605 | 40.573, 40.548, 43.394 |
| 8,192 | 277.623, 286.422, 257.324 | 153.353, 138.555, 140.553 |
| 32,768 | 1001.017, 999.636, 979.088 | 503.908, 510.530, 532.748 |

**Rejected prepublication overlap.** During validation, let the remote
source check the next 128 versions while the receiver checks the current
private entries, using the same bounded handoff as reconciliation. Connected
loopback SSH pulls, alternating streaming Copy in one isolated release
profiler, rereads off. Independent inventories and bytes passed all 40 jobs.
The intended 8,192-file validation phase improved 28.41%, but the paired
receipt gain was only 2.62%. Keep overlap confined to reconciliation.

| Shape | Validation ms A / B | Receipt ms A / B | Paired receipt savings | Peak MB A / B |
|---|---:|---:|---:|---:|
| 8,192 small | 75.83 / 53.04 | 990.67 / 954.43 | 2.62% | 10.08 / 10.16 |
| 1,024 folders | 79.38 / 68.60 | 653.66 / 649.23 | −3.17% | 10.66 / 10.70 |
| 300 mixed | 4.16 / 2.65 | 463.71 / 494.73 | −1.55% | 12.50 / 12.62 |

- Small A: 1023.75, 932.55, 922.21, 806.04, 1000.75, 1125.78, 980.60, 1027.44.
- Small B: 900.40, 905.44, 764.10, 762.69, 1021.10, 1181.22, 1279.19, 1003.42.
- Folders A: 680.92, 579.96, 626.41, 622.49, 889.89, 909.21.
- Folders B: 583.44, 599.19, 645.30, 653.16, 1197.30, 862.05.
- Mixed A: 683.26, 436.11, 491.30, 368.59, 384.42, 528.40.
- Mixed B: 563.28, 511.88, 477.57, 535.21, 407.06, 410.51.

### Time spent receiving small files

Disposable release profilers on the connected Thunderbolt route, streaming
push from a warm source, eight-byte files, fresh targets, and optional
rereads off. Three alternating pairs per shape. Both builds used the same
algorithm. A used existing counters (`bd9311a8`), and B timed additional
operations (`634fba24`). All 12 independent inventory and content checks
passed. Peak controller memory was 11.96/12.06 MB and receiver memory
13.21/13.32 MB. Host load varied substantially; differences between A and B
do not measure an optimization.

| Files | A receipts (ms) | B receipts (ms) |
|---|---|---|
| 4,800 in 960 groups | 3812.54, 1662.17, 2673.61 | 1593.05, 1630.63, 1326.64 |
| 16,384 in one group | 4244.00, 4810.94, 2708.23 | 2519.48, 5008.65, 4639.41 |

Medians for B in ms. Source command waits and root checks span the full
job. The extent timer includes file reads and sends. On the receiver, the
four workers overlap; each worker timer sums work across threads. The
parent and private install rows cover 4,795 and 16,382 worker items. The
remaining files used ordinary sequential installation.

| Operation | Nested | Wide |
|---|---:|---:|
| Source waiting for command | 759.51 | 3193.47 |
| Root identity | 80.25 | 221.55 |
| Parse and authorize requested entry | 5.32 | 14.54 |
| Source parent | 59.78 | 67.63 |
| Checked regular open | 86.47 | 351.28 |
| Extent handling including payload | 61.43 | 208.78 |
| File read alone | 6.58 | 21.05 |
| Span header and data send | 37.43 | 126.64 |
| Post-read source check | 12.74 | 43.20 |
| Metadata and reply flush | 33.44 | 101.56 |
| Final source check and close | 13.57 | 46.76 |
| Terminal reply | 3.10 | 10.43 |
| Receiver installation, elapsed | 710.30 | 3731.59 |
| Worker time, summed | 2057.75 | 14109.27 |
| Waiting for reader lock, summed | 294.81 | 1278.45 |
| Receive small frames, summed | 193.22 | 772.05 |
| Destination parent, summed | 259.73 | 444.04 |
| Install private files, summed | 1308.13 | 11760.50 |
| Receiver metadata application, all items | 36.01 | 111.15 |
| Validation, elapsed | 159.69 | 241.77 |
| Publication, elapsed | 116.00 | 114.75 |
| Reconciliation, elapsed | 138.42 | 240.84 |

Private installation dominates worker time in these samples. Separate
exclusive creation, writing, permission and timestamp updates, version
checks, and close before changing the reader or transport.

**Private file breakdown.** Four more alternating pairs per shape, with
the same algorithm in both arms (`a176a626` / `8f2daccb`). The second
profiler split the receiver's installation time into the intervals below.
All 16 independent checks passed. Peak controller memory was 12.01/12.04 MB
and receiver memory 13.30/13.40 MB. Times in ms.

| Files | Standard counters, receipts | Detailed counters, receipts |
|---|---|---|
| Nested | 1532.26, 3055.22, 1605.43, 2282.82 | 2968.60, 1289.69, 1794.55, 1915.58 |
| Wide | 4599.84, 3470.70, 2811.96, 2542.21 | 2107.45, 4253.02, 4207.33, 2334.82 |

| Interval, median | Nested | Wide |
|---|---:|---:|
| Installation, elapsed | 689.96 | 1816.27 |
| Total worker time, summed | 1840.78 | 6390.54 |
| Ordered reader wait, summed | 356.35 | 1314.97 |
| Exclusive file creation | 483.93 | 1318.12 |
| Write and extent handling | 135.60 | 572.97 |
| Extended attributes, flags, and ACL | 46.90 | 133.54 |
| Permissions and timestamp | 66.20 | 299.40 |
| Initial private name lookup | 14.52 | 49.06 |
| Descriptor and name check | 15.55 | 54.89 |
| Remaining checks and checked close | 137.78 | 865.80 |
| Final small-file slot check | 12.98 | 45.21 |

Per-file timers sum concurrent work, including sequential files except in
the final row. The close interval varied between 72.28 and 4340.30 ms
nested, and between 263.21 and 7308.83 ms wide. A slow group of closes
can account for most of the summed work in a trial. The measurements do
not attribute that delay to a particular filesystem operation.

**Time inside `close`.** Two instrumented release builds measured directly
around each receiver `close` call. Compare four workers (`e8a8be47`) with
one (`e83f1d65`) using the same queued reader. Five alternating pairs per
shape, same route, files, and verification setting. All 20 independent
checks passed. Peak controller memory 12.14/12.04 MB; receiver memory
13.47/13.27 MB. The profiler also sampled thread CPU time and recorded the
intervals for calls lasting at least 1 ms. Times in ms.

| Files | Four-worker receipts | One-worker receipts | Paired savings from one worker |
|---|---|---|---:|
| Nested | 1247.04, 1864.29, 1122.40, 1023.07, 1034.84 | 1387.24, 1327.84, 1160.38, 1159.89, 1253.52 | −11.24% |
| Wide | 1874.34, 1819.61, 1896.70, 1917.18, 2087.15 | 2315.12, 3739.50, 2290.88, 3662.55, 3612.36 | −73.08% |

Totals across the five runs per row. Elapsed coverage counts overlapping
slow calls only once. The thread CPU sample includes the timer overhead.

| Shape | Workers | Closes ≥1 ms / all | Summed slow time | Thread CPU | Elapsed coverage | All four closing together |
|---|---:|---:|---:|---:|---:|---:|
| Nested | 4 | 441 / 24,000 | 2215.57 | 6.75 | 586.75 | 521.57 |
| Nested | 1 | 0 / 24,000 | 0 | 0 | 0 | — |
| Wide | 4 | 7 / 81,920 | 25.71 | 0.20 | 22.28 | 0 |
| Wide | 1 | 517 / 81,920 | 2974.83 | 7.00 | 2974.83 | — |

All 441 slow nested closes occurred in the second four-worker run. The
longest individual close with four workers took 10.88 ms. One worker
also stalled on wide directories, reaching 443.39 ms in one call. Thread
CPU accounted for less than 1% of the summed slow time in each affected
group. These measurements identify waiting inside `close`; they cannot
distinguish kernel, storage, and scheduling causes. Keep all four workers
and check every close before accepting a private file.

### Streaming directory batches

In a disposable build, consecutive directories at one depth shared a
batch even when they had different parents. A depth change flushed the
batch to pin parents before installing children. The page limit stayed at
128. Both builds used streaming Copy, one pinned login, physical Thunderbolt
push, warm source files, fresh targets, and optional rereads off. All 48
copies passed independent inventory and content checks. Each review listed
only the root and requested zero hashes. The receiver requested each entry
once. Helper prefixes: `5a6f44e5` and `efd40a70`. Controller peaks:
10.45/10.42 MB; receiver peaks: 12.85/12.78 MB.

| Shape (parents × folders × files) | Directory batches | Baseline receipt ms | Candidate receipt ms | Median paired savings |
|---|---:|---|---|---:|
| 1,024 × 1 × 1 | 1,033 → 26 | 2603.85, 1824.83, 1802.57, 1373.16, 2158.97, 2672.52, 2151.17, 2588.23 | 2243.11, 2387.01, 2265.31, 1205.24, 1212.80, 1436.70, 1342.87, 1154.08 | 25.71% |
| 96 × 10 × 5 | 104 → 48 | 1412.44, 2371.19, 2671.20, 1547.99, 1455.75, 1341.60, 2689.59, 1147.16 | 2827.35, 1417.44, 1227.06, 2381.92, 2263.83, 2249.38, 1159.71, 1155.59 | −27.30% |
| 1 × 1 × 4,800 | 3 → 3 | 1033.38, 1682.07, 821.64, 827.05, 1946.64, 775.51, 824.12, 801.13 | 822.44, 856.34, 821.87, 840.10, 804.83, 773.34, 800.99, 1960.15 | 1.54% |

Reject broad batching. It saved 49.65% during installation on the
1,024-parent fixture but missed the receipt control limit on nested files.
The shared hosts showed substantial variance. Separate push and pull tests
verified a 417-entry tree, then injected an interruption after two directory
replies in a shared batch. Both receivers reported an unpublished failure
with an empty private store, and all 128 source files remained intact.

On the second Mac, 72 additional copies used the same unrestricted depth
rule and fresh fixtures. Each SSH build reused its own pinned login and
matching helper. First private bytes were observed independently, and
every final file was checked. The 1,024-parent tree used one folder with
one file per parent. The wide control had 4,096 files directly under the
selected root. Controller peaks: 11.14/11.13 MB. The local route had no
request latency to save.

| Route and fixture | Baseline receipt ms | Candidate receipt ms | Median paired savings |
|---|---|---|---:|
| Loopback pull, folders | 1458.695, 1276.632, 1328.439, 1112.844, 1125.725, 879.111 | 1382.287, 1186.975, 1001.729, 962.752, 1068.826, 1042.701 | 6.13% |
| Loopback pull, wide | 451.409, 416.830, 370.407, 398.152, 547.212, 411.700 | 638.364, 366.659, 328.964, 394.910, 408.088, 421.906 | 6.00% |
| Loopback push, folders | 1089.166, 1003.588, 928.039, 971.739, 982.304, 938.394 | 917.710, 814.657, 864.751, 982.165, 839.192, 895.598 | 10.69% |
| Loopback push, wide | 478.759, 403.653, 418.591, 386.701, 401.050, 403.838 | 482.052, 383.043, 334.054, 363.598, 390.470, 409.436 | 3.87% |
| Local, folders | 983.744, 936.477, 939.873, 838.916, 878.125, 854.078 | 1024.890, 862.373, 877.041, 957.279, 973.133, 901.679 | −4.88% |
| Local, wide | 395.725, 380.629, 423.992, 428.102, 427.699, 418.357 | 319.552, 355.719, 449.358, 496.563, 407.388, 405.617 | 3.90% |

**Remote pages containing at least 32 directories.** A narrower rule
kept ordinary sibling batches on other pages. The second Mac passed 48
loopback checks with the same fixtures and pinned logins. Peak controller
memory was 11.34/11.52 MB. Folder push fell short of the 10% gate.

| Route and fixture | Baseline receipt ms | Candidate receipt ms | Median paired savings |
|---|---|---|---:|
| Pull, folders | 1115.229, 1026.781, 1057.147, 1046.042, 1064.336, 1044.691 | 1002.780, 868.269, 976.187, 907.748, 949.783, 928.010 | 10.97% |
| Pull, wide | 567.679, 424.520, 410.990, 355.762, 437.496, 582.046 | 511.746, 431.103, 403.127, 537.854, 476.303, 449.586 | 0.18% |
| Push, folders | 1662.155, 2930.548, 939.862, 942.288, 900.888, 911.856 | 963.236, 840.407, 866.082, 2879.669, 845.238, 1382.736 | 7.01% |
| Push, wide | 523.315, 420.220, 422.642, 353.107, 437.246, 384.170 | 551.060, 2593.048, 433.476, 397.556, 391.229, 390.804 | −3.93% |

Physical repeat with the narrower rule, same three fixtures and route.
Helper prefixes `8c819648` / `0bc95374`. All 48 independent checks passed.
Controller peaks: 10.45/10.49 MB; receiver peaks: 13.06/12.94 MB.

| Shape | Directory batches | Baseline receipt ms | Candidate receipt ms | Median paired savings |
|---|---:|---|---|---:|
| 1,024 × 1 × 1 | 1,033 → 26 | 2470.15, 1929.40, 2741.26, 2729.60, 1546.39, 1507.72, 1547.17, 1440.37 | 2735.32, 1201.46, 1272.61, 1133.95, 1292.84, 2220.88, 5018.96, 2151.46 | 2.83% |
| 96 × 10 × 5 | 104 → 104 | 6268.49, 1587.67, 2516.96, 2059.40, 1556.46, 4725.95, 1691.76, 2490.63 | 3773.80, 4824.54, 1252.55, 1242.86, 4146.12, 1446.79, 1296.99, 4549.38 | 31.49% |
| 1 × 1 × 4,800 | 3 → 3 | 2762.21, 1534.17, 2909.85, 4185.37, 858.50, 3306.32, 1224.89, 812.35 | 855.95, 1061.60, 924.53, 795.73, 1798.32, 1278.71, 848.64, 1002.08 | 46.06% |

The 1,024-parent fixture saved 52.91% on installation but only 2.83%
through receipt. First private write regressed 6.87%. Both controls showed
large timing swings with identical batch counts. Reject the narrower rule
as well. Keep sibling batches.

### Streaming 70,528 entries

Two connected Thunderbolt pairs in AB then BA order. A inventoried the
selected new folder before approval. B approved one new root and streamed
its descendants. Both arms used the same release profiler, SHA-256
`aa679d36f58929377b4f0bb97fedf5a7fe61dc0f697a602b19524eeefd6d85fe`.
The synthetic tree contained a root, 197 packages, 17 groups per package,
and 66,981 eight-byte files. Each group held 20 files except the last,
which held 21. Each file stored its ordinal in little-endian order.
The fixture matches the reported entry count only. Optional rereads were
off. A separate receiver process verified the structure, types, file
link counts, sizes, and bytes of all four copies. A previous attempt hit
the verifier's time limit and contributed no timings.

Times in ms. Approval, first send, and receipt start at comparison.
First private write starts at receiver execution. Memory is decimal MB.

| Run | Approval | First send | First private write | Receipt | Controller / receiver peak |
|---|---:|---:|---:|---:|---:|
| A1 | 2166.29 | 3691.06 | 1524.46 | 11561.19 | 10.35 / 13.22 |
| B1 | 253.69 | 271.74 | 17.97 | 9467.42 | 10.34 / 13.58 |
| B2 | 137.87 | 155.16 | 17.24 | 8118.68 | 10.44 / 13.53 |
| A2 | 1784.42 | 3270.24 | 1485.81 | 10622.85 | 10.47 / 13.25 |

Median first send fell from 3480.65 to 213.45 ms, and receipt from
11092.02 to 8793.05 ms. Paired savings were 93.95% and 20.84%.
Remote review listings fell from 3,548 to one. Both paths read zero
content bytes for comparison. Receiver preflight took 779.2 and 761.3 ms
for A and 0.4 ms each for B. Installation and validation still dominated
the streaming runs. Two pairs establish a repeatable start on this fixture;
they do not establish a general file rate.

For B, the receiver spent a median 5,263 ms installing files, 1,692 ms
validating, 247 ms sealing, 448 ms publishing, and 882 ms reconciling.
The four workers accumulated 7,605 ms waiting for the ordered reader out
of 18,767 ms summed worker time. Summed worker time overlaps wall time.
Applying metadata accounted for 314 ms summed. The receiver issued 1,105
`STAT` requests for B versus 1,655 for A.

### Reading stored review pages

An isolated release profiler timed `Store::page` during execution, including
scratch reads, checksum verification, and decoding. A used the ordinary
inventory and B streamed the selected new folder. Each small and folder case
used four alternating pairs and each wide case used one pair. The loopback
SSH runs reused a pinned login. All 36 copies passed independent checks.
Times in ms, peak controller memory in decimal MB. The percentages are
medians of per-run ratios to time through receipt.

| Route and files | Decoded rows A / B | Page time A / B | Receipt A / B | Share A / B | Peak MB A / B |
|---|---:|---:|---:|---:|---:|
| Local, 8,192 small | 65,626 / 41,023 | 4.66 / 2.91 | 776.70 / 733.67 | 0.61% / 0.40% | 9.65 / 9.61 |
| Local, 1,024 folders | 17,417 / 11,273 | 1.64 / 1.18 | 534.14 / 498.93 | 0.31% / 0.24% | 10.54 / 10.41 |
| Local, 33,000 wide | 264,009 / 198,009 | 16.89 / 14.07 | 2939.04 / 2784.36 | 0.57% / 0.51% | 15.73 / 16.06 |
| Pull, 8,192 small | 65,626 / 41,023 | 4.48 / 3.11 | 819.36 / 789.72 | 0.55% / 0.39% | 9.92 / 10.20 |
| Pull, 1,024 folders | 17,417 / 11,273 | 2.30 / 1.49 | 956.19 / 633.25 | 0.23% / 0.23% | 10.59 / 10.69 |
| Pull, 33,000 wide | 264,009 / 198,009 | 25.35 / 16.02 | 5262.90 / 4468.05 | 0.48% / 0.36% | 15.71 / 15.88 |

Keep the checksummed stores. Even eliminating this entire cost would save
less than 1% at the median on each of these workloads. This profile does
not measure serialization or network decoding.

### Grouping tiny replies at the ordered reader

Isolated release build, same connected loopback SSH pull and fresh streaming
Copy destination for both arms. Optional rereads off. A used one response per
lock acquisition. B allowed each worker to read up to four responses while
holding the reader lock for batches consisting entirely of files at most
4,096 bytes. A large attribute block or fork stopped the group immediately.
All 40 independent inventory and byte checks passed. Times in ms. Worker
waits are summed across threads. Peak memory is for the controller.

| Shape | Reader wait A / B | Install A / B | Receipt A / B | Paired savings | Peak MB A / B |
|---|---:|---:|---:|---:|---:|
| 8,192 small | 837.07 / 1013.24 | 722.35 / 1040.33 | 995.65 / 1421.34 | −16.44% | 10.06 / 10.16 |
| 1,024 folders | 184.22 / 315.39 | 277.89 / 318.76 | 753.92 / 949.44 | −14.18% | 10.64 / 10.62 |
| 300 mixed | 1221.75 / 1255.06 | 432.60 / 442.11 | 592.91 / 593.13 | −17.02% | 12.53 / 12.44 |

- Small A: 1880.94, 923.31, 989.36, 1449.05, 1001.94, 982.38, 4105.50, 940.48.
- Small B: 1246.66, 1339.63, 1742.61, 1503.06, 3218.83, 1086.71, 1769.06, 1149.77.
- Folders A: 924.99, 981.33, 719.43, 611.46, 686.70, 788.41.
- Folders B: 888.96, 1184.39, 1153.05, 1009.92, 739.36, 821.73.
- Mixed A: 516.99, 640.93, 651.68, 583.15, 602.67, 430.68.
- Mixed B: 454.29, 362.24, 1070.76, 782.92, 601.37, 584.90.

Reject grouping. The mixed control used the ungrouped path and also varied
substantially. These shared-host results give no evidence that longer holds
reduce waiting or improve throughput. Keep one response per worker.

### Buffering tiny Thunderbolt writes

Two isolated engine-13 release profiler trials on the connected physical
bridge. Streaming push, eight-byte files, fresh destinations, and optional
rereads off. A sends each extent immediately. B sends the first extent
immediately, then buffers up to 4,096 bytes of tiny extents on the sender
when SSH input is already buffered. Drain before a blocking read, larger
write, or 512 bytes of control output. The second candidate required a
queued `DATA` tag. Both keep individual grants and one ordered reply per
receiver worker. Six alternating pairs per shape in the first trial, ten
in the second. All 64 independent inventory, link count, and byte checks
passed. Time in ms. Memory is median peak MB on controller and receiver.

| Trial, shape | Install A / B | Receipt A / B | Paired savings | Controller A / B | Receiver A / B |
|---|---:|---:|---:|---:|---:|
| 1, nested 4,800 | 573.75 / 503.55 | 1286.51 / 1046.50 | 12.26% | 9.81 / 9.84 | 11.46 / 11.22 |
| 1, flat 4,800 | 603.06 / 516.41 | 1170.73 / 1016.14 | 19.10% | 10.31 / 10.42 | 11.00 / 11.11 |
| 2, nested 4,800 | 559.52 / 504.12 | 1102.39 / 1077.16 | −0.33% | 9.76 / 9.85 | 11.41 / 11.41 |
| 2, flat 8,192 | 694.50 / 581.10 | 1099.18 / 1017.86 | 4.94% | 10.81 / 10.82 | 11.08 / 11.24 |

Receipt samples by pair, A / B:

- 1 nested: 1268.26, 1065.22, 1081.73, 1716.68, 1304.75, 2214.70 / 1221.71, 1003.39, 1032.44, 1273.50, 1060.56, 1024.70.
- 1 flat: 797.47, 1118.89, 997.69, 1550.11, 1412.86, 1222.57 / 601.29, 666.91, 1086.25, 1339.18, 946.02, 1207.58.
- 2 nested: 1486.80, 1249.26, 1200.33, 1020.60, 1107.29, 1070.30, 1097.49, 1190.76, 1038.32, 1088.77 / 1537.50, 1476.90, 1228.78, 1003.16, 999.27, 971.23, 1187.88, 1009.39, 1136.58, 1017.74.
- 2 flat: 1106.19, 1048.87, 1092.17, 1017.42, 1146.19, 1127.77, 1107.44, 1020.87, 1141.55, 1036.32 / 947.68, 1106.35, 1025.70, 1014.67, 1021.04, 1208.28, 1131.69, 982.21, 934.81, 970.92.

Trial 1 A/B helper SHA-256 prefixes: `fc55529e003a` / `c9f3dd1251b4`.
Trial 2: `8c78a07bb990` / `007466dd9a07`. The first run had substantial
variation even during approval. In the second, summed reader waits fell
from 840.78 to 654.63 ms nested and 1296.77 to 928.60 ms flat, but both
paired receipt savings missed 10%. Median flat first private write also
rose from 15.87 to 17.39 ms. Reject buffering; keep immediate TLS writes.

### Reusing checked parent directories

Engine-13, release profiler, streaming Copy on both arms, optional rereads
off. A retained the last complete parent chain. B also reused the common
prefix when switching folders, checking each live name against its pinned
directory. Each trial used a fresh disposable destination. The first local
screen used ten alternating pairs for 1,536 folders with one file each and
ten for 4,096 files across five subfolders. Directory opens on the folder
case fell from 29,198 to 18,442. Receipt medians fell from 873.14 to 759.59 ms
(15.10% paired savings). The control regressed 3.70% by paired median.

The first candidate compared path components one by one even for an exact
parent match. Twelve pairs per shape per route passed 144 independent checks.
Each SSH build had its own pinned login and matching helper. The physical
test used six pairs per shape of the 4,800-file fixture above; all 24
independent checks passed. Times in ms. Peak is controller memory on local
and loopback runs and the higher endpoint peak on the physical bridge.

| Route | Shape | Receipt A / B | Paired savings | Peak MB A / B |
|---|---|---:|---:|---:|
| Local | Folders | 738.00 / 633.45 | 18.29% | 10.76 / 11.00 |
| Local | Small | 373.08 / 367.04 | 3.70% | 9.37 / 9.37 |
| Loopback pull | Folders | 1069.85 / 929.82 | 13.14% | 11.09 / 11.21 |
| Loopback pull | Small | 692.95 / 712.06 | −5.78% | 9.80 / 9.81 |
| Loopback push | Folders | 1087.81 / 922.37 | 11.85% | 8.46 / 8.52 |
| Loopback push | Small | 423.58 / 426.32 | 0.20% | 7.96 / 8.01 |
| Thunderbolt push | Nested | 919.33 / 844.63 | 8.92% | 11.29 / 11.33 |
| Thunderbolt push | Flat | 530.31 / 524.71 | 0.14% | 10.63 / 10.60 |

Reject the first candidate. The small-file pull exceeded the 5% control
limit. On physical nested pushes, the median receiver directory opens fell
from 18,310.5 to 9,234 and validation fell from 110.20 to 83.24 ms. The
receipt gain fell short of 10%.

<details>
<summary>First prefix trials: individual receipt times, ms in paired order</summary>

| Trial | A | B |
|---|---|---|
| Local screen, folders | 927.27, 811.31, 890.24, 810.23, 826.76, 847.50, 897.41, 856.04, 905.07, 940.87 | 781.97, 677.02, 704.56, 652.14, 887.95, 813.17, 737.20, 731.71, 866.90, 814.85 |
| Local screen, small | 454.77, 594.23, 478.64, 490.51, 430.51, 480.74, 503.09, 431.74, 391.36, 414.40 | 473.03, 499.20, 433.68, 507.09, 459.80, 458.36, 446.01, 461.44, 452.74, 439.64 |
| Local, folders | 659.9, 737.0, 706.4, 741.3, 722.7, 775.4, 708.3, 844.4, 628.0, 868.0, 739.0, 847.0 | 575.8, 547.7, 551.2, 610.6, 799.2, 708.4, 539.5, 684.4, 656.3, 595.3, 677.4, 669.4 |
| Local, small | 404.6, 326.2, 363.9, 367.5, 325.8, 403.4, 332.1, 427.3, 387.5, 378.6, 353.5, 488.3 | 330.5, 325.6, 427.4, 424.6, 310.7, 392.3, 311.9, 341.8, 407.7, 341.1, 403.4, 413.3 |
| Pull, folders | 1177.2, 1070.0, 1069.7, 1056.1, 1032.1, 1155.2, 1157.9, 1050.5, 1040.3, 1078.7, 1045.1, 1071.3 | 1021.2, 923.8, 934.6, 912.2, 927.9, 984.3, 956.9, 960.4, 923.9, 908.3, 911.9, 931.8 |
| Pull, small | 771.2, 609.0, 630.4, 830.1, 1328.8, 715.0, 667.8, 695.0, 652.3, 832.2, 642.7, 690.8 | 621.8, 603.2, 699.9, 952.9, 799.2, 862.4, 746.0, 583.8, 696.2, 673.2, 949.9, 724.3 |
| Push, folders | 1190.9, 1135.3, 1155.0, 1362.6, 3769.1, 1074.2, 1101.4, 733.3, 731.8, 740.0, 723.7, 733.0 | 1068.5, 2507.2, 969.6, 1090.1, 898.2, 946.6, 948.2, 724.6, 648.1, 734.0, 638.1, 639.7 |
| Push, small | 415.3, 416.3, 439.3, 478.5, 423.2, 423.9, 417.3, 450.6, 530.3, 415.3, 416.1, 432.8 | 413.6, 429.5, 475.2, 425.9, 423.3, 421.8, 426.7, 423.9, 437.5, 434.6, 419.8, 426.9 |
| Physical, nested | 966.11, 910.87, 882.32, 927.79, 870.45, 963.44 | 1033.67, 844.62, 800.57, 848.25, 782.54, 844.64 |
| Physical, flat | 562.99, 512.99, 527.21, 555.53, 522.98, 533.41 | 524.09, 513.42, 525.32, 598.38, 526.76, 521.23 |

</details>

**Exact-match fast path.** The second candidate compares the complete
parent spelling first and only searches for a shared prefix when it differs.
It retains the same identity checks and eight-component limit. Both builds
include the source endpoint recheck before local publication. Twelve pairs
per folder workload and 24 per small-file control passed all 216 independent
checks. Times in ms. The folder case finished sooner in 35 of 36 pairs.
The largest paired receipt regression on a control was 0.83%.

| Route | Shape | First private file A / B | Receipt A / B | Paired receipt savings | Controller peak MB A / B |
|---|---|---:|---:|---:|---:|
| Local | Folders | 210.02 / 204.12 | 982.78 / 846.96 | 14.37% | 10.95 / 10.95 |
| Local | Small | 35.07 / 36.46 | 410.85 / 412.69 | 0.42% | 9.44 / 9.50 |
| Loopback pull | Folders | 235.02 / 235.65 | 941.68 / 817.50 | 11.03% | 11.06 / 11.00 |
| Loopback pull | Small | 73.77 / 73.52 | 511.45 / 522.67 | −0.78% | 9.77 / 9.74 |
| Loopback push | Folders | 183.69 / 205.44 | 745.96 / 697.73 | 10.82% | 8.51 / 8.44 |
| Loopback push | Small | 56.13 / 56.32 | 434.12 / 441.57 | −0.83% | 7.95 / 7.91 |

<details>
<summary>Exact-match trials: individual receipt times, ms in paired order</summary>

| Trial | A | B |
|---|---|---|
| Local, folders | 979.2, 986.4, 1050.0, 1004.8, 925.0, 1181.7, 944.0, 1081.4, 1010.6, 873.4, 899.9, 960.6 | 904.9, 844.3, 804.4, 1364.0, 778.1, 849.7, 882.4, 912.7, 863.6, 786.6, 800.5, 822.9 |
| Local, small | 510.7, 707.0, 501.0, 441.7, 418.0, 441.2, 403.6, 414.1, 408.2, 389.8, 378.9, 389.8, 399.1, 394.5, 403.7, 439.6, 428.1, 413.4, 398.4, 394.2, 391.6, 413.2, 408.4, 443.7 | 447.6, 684.2, 353.6, 429.8, 396.9, 470.8, 408.8, 767.1, 530.6, 414.4, 395.4, 405.9, 386.7, 390.8, 483.7, 418.3, 411.8, 393.6, 383.2, 402.4, 418.8, 413.6, 443.5, 407.7 |
| Pull, folders | 1036.7, 962.5, 895.2, 931.5, 1269.8, 1177.1, 1075.9, 905.8, 951.9, 930.2, 879.1, 891.8 | 934.3, 764.9, 806.7, 817.0, 1238.7, 1019.2, 902.1, 815.1, 765.7, 818.0, 818.4, 804.5 |
| Pull, small | 544.3, 633.9, 593.7, 629.1, 579.7, 579.7, 600.5, 501.0, 483.3, 496.5, 492.1, 537.0, 508.8, 504.4, 506.0, 492.4, 492.8, 512.9, 510.0, 541.2, 482.0, 521.4, 498.7, 521.3 | 530.9, 624.8, 609.6, 614.9, 594.2, 598.7, 564.2, 509.5, 533.0, 527.8, 496.8, 534.3, 504.2, 505.8, 503.6, 509.8, 501.5, 520.9, 511.4, 513.1, 536.0, 488.9, 519.5, 524.4 |
| Push, folders | 947.3, 863.9, 909.8, 899.2, 807.3, 730.4, 739.4, 746.9, 734.3, 745.0, 726.3, 735.4 | 860.9, 767.5, 736.8, 735.5, 721.8, 721.2, 674.3, 662.6, 653.1, 651.7, 657.0, 669.1 |
| Push, small | 426.2, 436.9, 439.6, 440.8, 435.8, 431.6, 432.4, 445.5, 451.6, 443.0, 394.1, 366.4, 418.7, 415.4, 414.3, 457.2, 465.0, 456.6, 441.4, 418.5, 418.5, 420.9, 424.8, 469.3 | 437.5, 443.1, 423.8, 422.7, 440.0, 443.1, 447.5, 446.1, 448.2, 439.7, 374.5, 370.1, 416.9, 428.6, 417.1, 462.4, 467.4, 452.5, 478.8, 461.3, 417.1, 437.0, 459.8, 452.8 |

</details>

**Physical check of the exact-match variant.** Six alternating pairs per
shape on the same 4,800-file Thunderbolt fixture. All 24 copies passed
independent checks. Both arms used streaming. Times in ms. Peak memory is
the higher of the controller and receiver peaks.

| Shape | First send A / B | First write A / B | Receipt A / B | Paired receipt savings | Peak MB A / B |
|---|---:|---:|---:|---:|---:|
| Nested | 116.73 / 115.35 | 7.66 / 7.79 | 1159.86 / 1104.48 | 7.69% | 11.66 / 11.68 |
| Flat | 124.16 / 128.09 | 9.42 / 9.80 | 594.17 / 622.45 | −3.31% | 10.53 / 10.60 |

- Nested A: 1406.22, 1107.13, 1142.37, 1209.50, 1177.34, 969.32.
- Nested B: 1162.54, 1087.96, 1036.59, 1135.45, 997.09, 1120.99.
- Flat A: 644.45, 632.26, 628.55, 543.29, 535.94, 559.79.
- Flat B: 633.32, 655.49, 647.06, 611.57, 563.02, 538.89.

Reject the second variant. Nested receiver opens fell from 20,899.5 to
9,678 and validation fell from 148.95 to 106.11 ms. Physical receipt savings
missed the 10% goal for both variants. Retain the complete-parent cache and
the regression checking different parents with identically named children.

### Streaming capacity trials

Development engine-13, connected Thunderbolt push, shared Macs, optional
rereads off. Each release harness used the matching packaged helper.
Bridge counters, receiver inventory, and per-file SHA-256 passed. Times
below are seconds, including process exit; independent checks are separate.

An interim build with concurrent reservation syncs (helper SHA-256
`78d5e575cd850ddc5cf8ddae8ecef5a60aa9c2fb77c71cf9d1f0796d636c9342`)
sent 2,000 files of 200 MB with five shared APFS prefixes and distinct
4,096-byte tails. Approval: 0.1760; streaming phase: 0.1790; publication:
136.8372; receipt and exit: 136.9679 (2.920 GB/s); independent verification:
232.877. The 4 GB mixed pushes took 6.3212, 7.4049, and 8.4327, with
independent checks of 2.088, 2.123, and 2.095. Median: 0.540 GB/s.
Both workloads missed their targets. Warm source blocks, varying host
load, and differing file counts limit comparisons across builds.

The complete-intent barrier build before the additional checks (helper
`fdb45f06146bd83a00e2be7f1b1f63ce5b32f5149499d9a472b7e809da3fba79`)
passed 11 two-Mac tests. The 20,000-file sample reached receipt in 1.657 s.
Three mixed pushes took 5.2971, 3.3504, and 2.8563 s (median 1.194 GB/s).
Independent checks took 1.801, 1.817, and 1.802 s.

With the six safety fixes and before the additional local endpoint check,
the packaged and installed helpers matched SHA-256
`f88501cd686dee4ede911884332793b5ccc3acc609a7e3e5526e636d94fb42be`
before and after the run. All 11 physical SSH and Thunderbolt tests passed.
The native 20,000-file sample took 0.158 s to review, 2.225 s through receipt,
and 2.368 s through inspection. Its independent check took 0.328 s.

| Connected upload | Approval | Streaming | Staging | Publishing | Verifying | Receipt and exit | GB/s | Independent check |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Mixed 4 GB, 1 | 0.1554 | 0.1580 | 4.1185 | 4.4272 | 4.5173 | 4.7483 | 0.842 | 1.789 |
| Mixed 4 GB, 2 | 0.1289 | 0.1311 | 2.8794 | 3.0693 | 3.1331 | 3.2860 | 1.217 | 1.799 |
| Mixed 4 GB, 3 | 0.1027 | 0.1058 | 2.6294 | 2.8373 | 2.9094 | 3.0755 | 1.301 | 1.870 |
| Dense 400 GB | 0.1810 | 0.1869 | 131.4701 | 131.4968 | 131.5058 | 131.6046 | 3.039 | 155.693 |

Phase times are cumulative from the engine call. The 400 GB fixture used
five APFS seeds and 2,000 unique tails. The total with independent checks
was 287.298 s. The mixed fixture cloned 100 large payloads and wrote 18,000
distinct small files. Neither the dense result nor the mixed median reached
the throughput goal.

**Endpoint recheck and exact parent matching.** The signed engine-13
helper matched the peer before and after the capacity run (SHA-256
`0a157839027a6219e12ead5a76515b25119503ee076d2a761775d37917c4efbe`).
PairSync 0.16.0-dev, build 25d1, passed strict signature verification,
the library/header check, and all 11 physical tests. The 20,000-file
sample reached review at 0.147 s, receipt at 2.556 s, and inspection at
2.714 s. Independent verification took 0.403 s. Fresh comparisons found
zero changes at 0.511 and 0.475 s, and four expected changes at 0.460 s.

| Connected upload | Approval | Streaming | Staging | Publishing | Verifying | Receipt and exit | GB/s | Independent check |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Mixed 4 GB, 1 | 0.1413 | 0.1443 | 3.8244 | 4.1660 | 4.2409 | 4.5146 | 0.886 | 1.962 |
| Mixed 4 GB, 2 | 0.1486 | 0.1516 | 3.1090 | 3.3144 | 3.3899 | 3.5459 | 1.128 | 1.959 |
| Mixed 4 GB, 3 | 0.1191 | 0.1222 | 3.0860 | 3.3073 | 3.3918 | 3.6086 | 1.108 | 1.990 |
| Dense 400 GB | 0.1789 | 0.1820 | 171.4368 | 171.6762 | 171.7156 | 171.9856 | 2.326 | 189.101 |

These used the same warm clone-backed fixtures. The 400 GB run took
361.087 s including the independent check. The mixed median was 1.108 GB/s.
Host load varied. Separate capacity samples cannot isolate the effect of
the endpoint check. Cold data and a 400 GB reverse run require more space.

**Distinct mixed files in both directions.** The instrument-free development
helper matched the signed peer SHA-256
`0a157839027a6219e12ead5a76515b25119503ee076d2a761775d37917c4efbe`
before and after the three rounds. Use `--engine --stream --mixed
--connected-only --rounds 3 --compare`. The 4 GB source contains 20,000
individually generated files. Each upload was followed by a download
to a fresh directory. All six inventory and SHA-256 checks passed.
Times in seconds, with review included in receipt and process exit.
The independent check includes queue time for the remote verifier.

| Direction | Approval | Receipt and exit | GB/s | Independent check | Quick on / off |
|---|---:|---:|---:|---:|---:|
| Push 1 | 0.1660 | 4.8945 | 0.817 | 26.440 | 0.5502 / 1.7736 |
| Pull 1 | 0.1429 | 3.9392 | 1.015 | 2.529 | 0.6047 / 1.8816 |
| Push 2 | 0.1345 | 3.9703 | 1.007 | 2.460 | 0.6019 / 1.7314 |
| Pull 2 | 0.1514 | 3.5088 | 1.140 | 2.543 | 0.5366 / 1.5557 |
| Push 3 | 0.1273 | 3.6546 | 1.095 | 2.284 | 0.6283 / 1.6611 |
| Pull 3 | 0.1449 | 3.4672 | 1.154 | 2.554 | 0.5274 / 1.4989 |

Median upload and download speeds were 1.007 and 1.140 GB/s. Quick Mode
read zero content bytes. With Quick Mode off, the comparison read
4,032,768,000 bytes per endpoint, including head probes. Every row in all
12 comparisons was unchanged. Two native 20,000-file samples with this
helper took 2.473 and 2.256 s through receipt, 2.682 and 2.418 s through
inspection, and 0.584 and 0.406 s for independent checks. All 11 physical
tests passed in both runs.

**Build with parallel cancellation cleanup.** The signed engine-13 helper
in PairSync 0.16.0-dev (25d1) and on the peer matched SHA-256
`4a5337a1b88bb00b6fe80fb434389ca3229f4cc2d636d839e76b90fc0331c76b`.
The C header matched the library and bundle metadata at SHA-256
`0d4806162aac36cb0f596482f49f08fbce464b13c0c223a9bd22556c11b7e070`.
All 11 physical tests and strict signature verification passed. On the
20,000-file native bridge sample, review took 0.145 s. The receipt arrived
at 2.116 s and inspection completed at 2.269 s. Independent verification
took 0.357 s. Fresh comparisons found zero changes in 0.448 and 0.457 s,
and four changes in 0.453 s after edits. The 400 GB and two-way mixed
results above belong to the build with serial cancellation cleanup.

The parallel cleanup build also ran the same connected, unique 4 GB mixed
fixture. The signed helper matched before and after the six jobs. All
independent inventory and SHA-256 checks and all 12 unchanged comparisons
passed. Median rates were 0.936 GB/s for uploads and 0.894 GB/s for downloads.
These shared-host samples do not isolate cleanup performance.

| Direction | Review | Receipt and exit | Independent check | Quick on / off |
|---|---:|---:|---:|---:|
| Push 1 | 0.1608 | 4.4952 | 2.081 | 0.8830 / 2.1588 |
| Pull 1 | 0.1577 | 5.4091 | 2.809 | 0.8598 / 2.6330 |
| Push 2 | 0.1280 | 4.1635 | 1.966 | 0.8671 / 2.1517 |
| Pull 2 | 0.1535 | 4.2478 | 2.834 | 0.8994 / 2.6353 |
| Push 3 | 0.1358 | 4.2725 | 2.026 | 0.8518 / 2.0419 |
| Pull 3 | 0.1590 | 4.4751 | 2.753 | 0.8036 / 2.0022 |

**Build with per-removal checks.** The signed helper in PairSync 0.16.0-dev
(25d1) and on the peer matched SHA-256
`b03672822b00d7cf2774a65f38e203fc0dc9cd8491011c417cf85434020fde17`.
Strict signature, header, and engine-13 protocol checks passed. All 11
physical tests passed with the original Mac controlling both push and pull.
For 20,000 files, review took 0.192 s, streaming began at 0.207 s, receipt
arrived at 2.867 s, and inspection finished at 3.152 s. Independent
verification took 0.432 s. Clean repeat comparisons took 0.605 and
0.543 s. The edited comparison found all four expected changes in 0.514 s.

The same signed helper completed six connected 4 GB mixed streaming jobs.
Independent inventory, SHA-256, and all 12 clean comparisons passed.
Median rates were 0.694 GB/s pushing and 0.841 GB/s pulling. Times in
seconds, including exit in the transfer time. The separate warm 400 GB
push used five APFS seeds and 2,000 distinct tails. Review took 0.2734 s,
streaming began at 0.2764 s, and the transfer took 209.5849 s (1.909 GB/s).
Independent inventory and SHA-256 took 180.329 s. Neither throughput
target was met. These runs on shared Macs do not isolate the cost of the
cleanup changes, which run only when stopping a job.

| Job | Review | Transfer | Independent check | Quick on / off |
|---|---:|---:|---:|---:|
| Push 1 | 0.2983 | 4.7471 | 2.142 | 0.8052 / 2.1802 |
| Pull 1 | 0.1456 | 5.3684 | 2.708 | 1.1257 / 2.3202 |
| Push 2 | 0.1267 | 5.7669 | 5.358 | 0.8182 / 2.4197 |
| Pull 2 | 0.1443 | 4.5736 | 3.063 | 0.8697 / 2.3000 |
| Push 3 | 0.1709 | 6.2943 | 2.573 | 0.8417 / 2.3998 |
| Pull 3 | 0.1574 | 4.7583 | 3.744 | 1.2209 / 3.2113 |

With the second Mac controlling a separate isolated build (`fbb042ca…`),
the SSH directory round trip passed, but seven of the 11 tests failed at
Thunderbolt connection setup. A disposable TCP listener reproduced the
same `EHOSTUNREACH` with a bridge-bound socket launched under that Mac's
Ripsaw runner. The socket connected from its ordinary SSH shell. Scoped
routes and SSH over the bridge worked in both directions. The reason for
the difference between execution environments remains unconfirmed.
An isolated diagnostic build (`03f5fb47…`) passed both explicit SSH tests
from that runner. The separate Thunderbolt test failed before approval
and preserved the OS error alongside the cable, Local Network, and SSH
guidance. No automatic transfer retry occurred.

**Build with the 256-file cleanup threshold.** Both Macs and the signed
development bundle matched helper SHA-256
`5c7ac8b61015f95df7cc06c2cb7a262897a52368829204980dc83b4a316fd44e`.
All 11 physical tests passed with the original controller. The 20,000-file
sample reached review at 0.147 s, streaming at 0.162 s, receipt at 2.733 s,
and inspection at 2.896 s. Independent verification took 0.394 s. Clean
reviews took 0.441 and 0.520 s. The edited review found four changes in
0.472 s. Loopback cleanup after 2,048 private files took 76 ms for a push
and 70 ms for a pull.

From the second Mac's ordinary SSH shell, a separate Rust test streamed
40 files of 4,096 bytes each over verified Thunderbolt. Push took 0.302 s
and pull 0.286 s through receipt. Each receiver passed an independent
inventory and byte comparison. Quick Mode on/off reviews took 0.164/0.122 s
after push and 0.183/0.129 s after pull. This test isolates the initiator
and launch environment. It does not explain the scheduler's route error.

**Inventory-only Copy review.** Helper SHA-256
`5cf8e14371dfa93eacd8b70ef1285dbaa86380af7dc281abe724c674f2e35ed5`
matched the engine-13 bundle and peer. The original controller passed
all 11 physical tests. A 20,000-file push with optional rereads off took
0.161 s to review, 0.175 s to streaming, 2.896 s to receipt, and 3.099 s
through inspection. The independent check took 0.539 s. Clean comparisons
took 0.483 and 0.495 s, and the edited comparison found all four changes
in 0.520 s. Filters took 0.88, 0.83, and 1.05 ms. On loopback SSH after
2,048 files, the controller returned in 4 ms on push and 383 ms on pull.
Empty recovery storage was observed at 88 and 416 ms respectively.

The second controller ran the same release XCTest bundle from its ordinary
SSH shell. All 11 tests passed in 33.35 s, including directory round trips
over both SSH and verified Thunderbolt, selection boundaries, sparse files,
and returned bytes. The separate Rust check on 40 files passed both receiver
inventories and all bytes. Through receipt: 0.317 s push and 0.272 s pull.
Quick Mode on/off: 0.153/0.128 s after push and 0.161/0.135 s after pull.
Both installed helpers matched the package before and after the run.

**Streaming workspace sampling.** A release run on the second Mac completed
a 2,048-file SSH push without the workspace observing any nonzero streaming
bytes. The live-progress assertion failed. A bounded startup check samples
every 25 ms for the first five intervals or until bytes arrive, then uses
125 ms. The original assertion and all file comparisons stayed in place.
Elapsed times from Copy in the workspace model, in ms, with independent
content verification enabled. Screen presentation time is unmeasured.

| Controller | First progress | First streaming bytes | Receipt | Listing ready |
|---|---:|---:|---:|---:|
| Original, focused 1 | 15.50 | 101.84 | 366.49 | 400.07 |
| Original, focused 2 | 15.24 | 105.65 | 362.27 | 396.68 |
| Original, focused 3 | 15.57 | 239.18 | 984.62 | 1,022.74 |
| Original, focused 4 | 12.38 | 105.16 | 383.95 | 417.21 |
| Original, focused 5 | 12.35 | 112.76 | 418.67 | 460.11 |
| Original, full suite | 15.29 | 106.11 | 374.00 | 413.69 |
| Second, full suite | 15.47 | 85.66 | 359.62 | 388.28 |

On the second Mac, a separate trace sampled the Rust job alongside the
workspace. Twelve runs per build observed bytes directly from the engine
at medians of 56.47 and 56.12 ms. The workspace's first nonzero streaming
sample arrived at medians of 184.13 and 83.23 ms. The median within-run
delay from engine observation to workspace observation fell from 127.66
to 28.38 ms. Both groups passed every assertion. The groups ran in sequence
under different loads. Use these traces to assess sampling delay only.

- Ordinary cadence, ms: 186.78, 184.23, 171.25, 180.99, 184.21, 178.83, 185.32, 179.94, 182.62, 187.21, 184.04, 185.00.
- Startup cadence, ms: 86.71, 80.07, 83.15, 87.99, 79.53, 87.66, 87.59, 85.37, 82.18, 83.31, 78.97, 67.85.

Each Mac passed 202 tests with 13 environment skips, the two APFS image
tests, and the SSH exhaustion test. At 2,048 staged files, push/pull cleanup
took 76.54/63.55 ms on the original Mac and 76.31/68.10 ms on the second.
The rebuilt development app retained helper `5cf8e143…`. The original
controller passed all 11 physical tests. The repeated 20,000-file sample
reached review at 0.146 s, streaming at 0.161 s, receipt at 2.760 s, and
inspection at 3.321 s. Independent verification took 0.513 s. Repeat reviews
took 0.626 and 0.595 s. The edited review found four changes in 0.487 s.

**Copy execution request checks.** Engine-13 helper SHA-256
`26234609e824b9996fda93c486633ecde947fcc9eeed0aeebe73380872eccebb`
matched the signed development bundle and both installations. The source
test checked all 18 combinations of request, mode, and verification. Both
Macs passed 202 Swift release tests with 13 environment skips, the APFS
image tests, SSH exhaustion, and 11 physical tests per controller.
The second controller used an ordinary SSH shell. It passed independent
inventory and byte checks in both directions and four clean comparisons.

The original controller's 20,000-file push with optional rereads off
reached review at 0.161 s, streaming at 0.176 s, receipt at 2.177 s, and
inspection at 2.340 s. Independent verification took 0.383 s. Clean reviews
took 0.463 and 0.470 s, and the edited review found four changes in 0.473 s.
On the 2,048-file loopback test, first streaming bytes appeared at 106 ms
and 81 ms on the two Macs, respectively. Their listings were ready at
454 and 236 ms. Private cleanup after 2,048 files took 84/70 ms on the
original Mac and 46/44 ms on the second (push/pull).

### One million files: APFS and transport references

Whisk `870e77d` with engine-13 working changes. These experiments separate
native filesystem work, synthetic wire traffic, and reviewed Copy. They ran
on two shared Macs. Times are wall seconds unless marked otherwise. The
experiments have different cache and load conditions; adding or subtracting
their durations does not predict Copy time.

**Native APFS.** A disposable C probe created 1,000 groups of 1,000 files
under 100 parents. It used exclusive creation, one unique six-byte write,
`fsetattrlist` for mode and nanosecond mtime, `flistxattr`, `fstat`, and
checked close. Separate single-thread scans checked literal names, types,
sizes, modes, link counts, and mtimes. The packed scan checked uniqueness
and completeness. Four readers independently reopened every file and checked
its metadata and exact bytes before removal. Directory setup and removal are
outside the file timers. No private tree, journal, wire traffic, or receipt.

| Mac | Workers and assignment | Setup | Create | `fstatat` | `getattrlistbulk` | Reopen and verify | Unlink |
|---|---|---:|---:|---:|---:|---:|---:|
| Original | 6, whole groups | 0.041 | 30.310 | 10.752 | 6.511 | 27.474 | 33.312 |
| Original | 4, 32-file chunks | 0.067 | 52.999 | 12.679 | 6.650 | 28.439 | 39.324 |
| Second | 6, whole groups | 0.033 | 16.874 | 4.586 | 1.318 | 23.297 | 11.342 |
| Second | 4, 32-file chunks | 0.043 | 19.326 | 5.853 | 1.223 | 25.130 | 20.664 |

One observation per row. Bulk ran first with six workers and second with
four. The two runs vary worker count, assignment, and descriptor reuse
together. These are attainable times, not hard limits or a scheduling
decision. On the original Mac the faster creation sample alone used the
entire 30 s budget.

Smaller sweep: 42 checked trials per Mac, 16,000 files per trial. Creation
times in ms for 16 groups of 1,000 files. The two passes reversed worker
and assignment order. Both schedules paid for opening each assigned
directory or chunk. Other shapes included one flat directory and 500 groups
of 32 files.

| Workers | Original, chunks | Original, groups | Second, chunks | Second, groups |
|---:|---|---|---|---|
| 1 | 1263.57, 834.55 | 1132.63, 829.93 | 829.25, 823.60 | 842.10, 821.38 |
| 2 | 840.38, 551.00 | 965.21, 548.86 | 515.23, 508.30 | 523.75, 503.04 |
| 4 | 658.54, 403.19 | 610.73, 512.38 | 302.30, 300.20 | 304.49, 309.92 |
| 6 | 593.98, 645.55 | 512.98, 446.63 | 281.91, 274.31 | 274.84, 269.78 |
| 8 | 548.51, 466.99 | 488.46, 442.89 | 295.27, 301.25 | 273.83, 267.59 |
| 12 | 526.21, 478.36 | 492.81, 472.12 | 316.99, 316.91 | 276.81, 279.33 |

With four workers owning groups, empty creation and close took 260.72,
286.70 ms on the original Mac and 191.03, 183.39 ms on the second. Adding
six-byte writes gave 413.97, 350.97 and 259.61, 258.32 ms. Adding mode and
time gave 440.28, 442.15 and 288.87, 295.74 ms. The table includes the
descriptor inspections as well. More than six workers gave little consistent
benefit. On the second Mac, four workers took 290.48, 301.34 ms in one flat
directory and 289.76, 295.02 ms across 500 groups. The original Mac took
466.35, 434.87 and 427.45, 433.22 ms, respectively.

**Reproducible Rust probe.** Run the macOS release test below on disposable
APFS storage. `WHISK_GROUPS` defaults to 16 and accepts 1–1,000;
`WHISK_WORKERS` defaults to six and accepts 1–12. The probe requires
20 GB free plus 10,000 bytes per file at startup. It monitors free space
while creating groups. It uses Whisk's mode/time, checked close, packed
attribute parser, and version equality. The writer includes directory
setup and excludes attribute inspection. An independent byte and metadata
inventory builds the expected manifest for one group at a time. Each scan
enumerates the full group, matching literal names against a byte arena
with 32-bit offsets, complete versions, and a duplicate-detection bitset.
The bitset is 128 bytes for 1,000 files. The order of the two warm scans
alternates by directory. Both scans must account for every expected name.

```sh
WHISK_GROUPS=1000 WHISK_WORKERS=6 cargo test --locked --release \
  --features profile-sync --lib scan::manifest -- --include-ignored --nocapture --test-threads=1
```

With separate full stamps and end offsets, one million files and six workers
gave the following single samples. Other work overlapped these runs. The
storage cost of the independent walk dominates the two warm scans.

| Mac | Create | Independent inventory | Individual | Packed | Recursive removal |
|---|---:|---:|---:|---:|---:|
| Original | 35.006 | 99.550 | 1.351 | 0.643 | 45.566 |
| Second | 28.440 | 145.043 | 2.459 | 1.218 | 159.967 |

**Synthetic Thunderbolt memory sink.** A disposable helper (`d81050ec`)
exercised the SSH control connection, TLS data stream, 128-entry pages,
exact `DATA` requests, and small-file reply parser. Each side validated
the index-derived paths and versions. The receiver checked one extent and
all six bytes for each index, then acknowledged the total. Timing starts
after connection and ends at that acknowledgment. There is no disk I/O for
the files, source discovery, independent reread, journal, or Copy receipt.

| Records | Individual response writes | Grouped control and data writes |
|---:|---:|---:|
| 1,025 | 0.0215 | 0.0245 |
| 50,000, alternating | 1.0449, 1.0280 | 0.7115, 0.6976 |
| 1,000,000 | 29.7651 | 16.5931 |

The million-record runs used one sample per arm. The grouped writer knew
the entire response in memory. Real source reads and destination writes
can overlap; waiting for a whole page can waste that opportunity.

### Private directory manifest trials

Connected Thunderbolt streaming push, release profiler, fresh targets,
eight-byte index payloads, and optional rereads off. A used the production
algorithm. B gathered sorted single-link private file names and expected
stamps from the checksummed staging records. Each group used a byte arena,
32-bit end offsets, and a bitset. A bulk scan between live ancestor checks
matched each expected file exactly once. The prototype repeated the scan
after activation before the exclusive rename. It used individual lookups
for short runs and overflow, capped the manifest at 4,096 names and 262,144
name bytes, and kept directory counts, withdrawals, and link checks. The
trials measured through receipt. An independent receiver walk checked
names, counts, types, link counts, and all file bytes.

Four alternating pairs of 20,000 files in 20 directories, then three
pairs of 4,800 files in 960 directories. A/B helper prefixes `2664e098`
and `eae9691b`. All 14 checks passed. For 20,000 files, receiver lookup
counts fell from 120,229 to 80,229. Median validation fell from 224.78
to 187.33 ms and publication from 69.93 to 31.41 ms. Controller/receiver
median peaks were 9.90/10.63 MB and 9.90/10.91 MB. Paired receipt savings
were **5.27%** on the intended case and **−3.28%** on the control. The
four receipt savings were 13.71%, 3.78%, 6.76%, and −2.44%. The owner
accepted a smaller gain for this work. The general 10% threshold remains.

- 20,000 receipts (ms), A: 2549.97, 2059.86, 2058.52, 1921.25; B: 2200.38, 1982.06, 1919.38, 1968.05.
- 4,800 receipts (ms), A: 846.41, 796.98, 764.30; B: 830.76, 845.70, 789.39.

**Four source workers and a full-page barrier.** A/B `2393dc4d` and
`e42e9f5a`. Added concurrent checked reads of tiny single-link files and
ordered, grouped control and data output to B. Each batch had to finish
before any reply was sent. The experimental writer capped buffered metadata
and was restricted to these fixtures. All 14 checks passed. On 20,000 files
median installation rose from 1506.12 to 1788.34 ms, and first private
write rose from 7.88 to 9.74 ms. Median controller/receiver peaks were
9.90/11.20 MB and 10.16/11.30 MB. Paired receipt regressions were 6.79%
and 12.22%. Reject the full-page barrier.

- 20,000 receipts (ms), A: 2523.86, 2267.09, 2402.31, 2281.29; B: 2735.88, 2943.85, 2433.68, 2399.29.
- 4,800 receipts (ms), A: 1162.68, 1152.19, 1146.75; B: 1503.31, 1291.74, 1286.86.

**Bounded producer queues.** A/B `86e31f5a` and `b1b14e81`. Four readers
each queued at most eight replies. The sender drained in request order,
sent the first response immediately, then grouped up to 12 replies. The
private manifest remained in B. Six alternating pairs per shape. All 36
independent checks passed. Median first receiver write on 20,000 files was
7.18 / 7.10 ms and installation took 1188.17 / 1207.14 ms. The overall
gain came from the later passes. The experiment did not meet the adoption
threshold. The queues and experimental command remain outside the engine.

| Files and shape | Receipt ms A / B | Paired savings | Controller peak MB A / B | Receiver peak MB A / B |
|---|---:|---:|---:|---:|
| 20,000 in 20 groups | 1910.86 / 1804.12 | 6.17% | 9.75 / 10.12 | 11.29 / 11.48 |
| 8,192 in one group | 908.79 / 892.75 | 2.28% | 10.72 / 11.03 | 12.07 / 12.31 |
| 4,800 in 960 groups | 1077.22 / 1097.55 | −1.96% | 9.70 / 10.00 | 12.25 / 12.04 |

- 20,000 A: 2806.84, 1893.46, 1908.96, 1937.58, 1912.76, 1902.46.
- 20,000 B: 2457.29, 1805.46, 1833.27, 1793.92, 1776.76, 1802.78.
- 8,192 A: 913.19, 861.55, 869.25, 904.39, 913.87, 1001.39.
- 8,192 B: 895.20, 915.99, 863.15, 859.26, 890.29, 910.63.
- 4,800 A: 1066.81, 1083.41, 1071.80, 1035.29, 1113.18, 1082.63.
- 4,800 B: 1092.99, 1102.12, 1081.21, 1057.91, 1104.60, 1115.96.

**Isolating the queues.** The 6.17% includes the manifest. To measure
the incremental effect, A (`086fa39a`) used the prototype manifest and B
(`bc0e02a9`) added the four producer queues and grouped replies. Same
fixture, route, and verification policy. All 36 independent checks passed.
On 20,000 files, both arms issued 80,229 receiver lookups. B took longer
to install in all six pairs, and longer through receipt in five. Its
median first write was 6.19 ms versus 6.04 ms. Host load varied sharply,
especially on the nested control. Keep the manifest without the queues.

| Files and shape | Receipt ms A / B | Paired savings | Controller peak MB A / B | Receiver peak MB A / B |
|---|---:|---:|---:|---:|
| 20,000 in 20 groups | 1873.00 / 2141.02 | −9.12% | 9.83 / 10.11 | 11.35 / 11.57 |
| 8,192 in one group | 854.90 / 1011.61 | −10.26% | 10.72 / 11.03 | 11.45 / 11.82 |
| 4,800 in 960 groups | 2986.28 / 3112.77 | −6.86% | 9.72 / 9.99 | 12.01 / 12.09 |

- 20,000 A: 2220.18, 1885.96, 1986.20, 1810.10, 1860.04, 1831.93.
- 20,000 B: 2338.27, 2298.27, 1997.57, 2213.46, 1838.50, 2068.58.
- 8,192 A: 638.59, 865.49, 948.47, 828.92, 844.31, 933.18.
- 8,192 B: 516.98, 1033.09, 990.12, 745.28, 1066.40, 1083.76.
- 4,800 A: 4147.09, 3207.08, 3186.51, 2743.38, 2786.04, 2025.37.
- 4,800 B: 3157.64, 3561.36, 4040.13, 3067.91, 2207.39, 2079.66.

Two other isolated combinations each passed 14 independent checks:

- **Eight queued validation requests** (`fd6e3d20` / `7b2983c0`). Each
  retained at most 128 versions. Paired validation savings were 42.24% on
  20,000 files but installation time varied by more than 3×. Paired
  receipt savings were −4.35% and −3.45% on the two shapes. Controller
  peaks were 9.83 / 9.96 MB and 9.75 / 9.75 MB, receiver 11.28 / 11.56 MB
  and 12.17 / 12.21 MB. Keep the single-request version checks.
  - 20,000 ms A: 5356.01, 4041.98, 2996.32, 2405.33; B: 6510.42, 5470.46, 2563.85, 2096.37.
  - 4,800 ms A: 2387.69, 2166.40, 1969.49; B: 2470.11, 2399.79, 1909.79.
- **Six receiver workers on batches of at least 96 single-link siblings up
  to 4,096 bytes** (`0e57d64d` / `12478158`). Paired installation savings
  were 4.76% on 20,000 files. Paired receipt savings were 7.80% and 3.05%.
  Controller peaks were 9.83 / 9.81 MB and 9.73 / 9.65 MB, receiver
  11.32 / 11.32 MB and 12.11 / 11.93 MB. This comparison did not isolate
  worker count from the manifest. Keep four receiver workers.
  - 20,000 ms A: 2180.51, 2277.65, 2241.54, 2161.70; B: 2150.33, 1985.08, 2021.06, 2037.29.
  - 4,800 ms A: 1236.46, 1161.00, 1286.11; B: 1155.30, 1318.66, 1246.91.

**Excluded 100,000-file prototype trial.** One attempt failed to resolve
the peer before testing. A repeat (`4b7e2d07` / `c0e4a9e0`) recorded eight
receipts, but the combined independent inventory and byte check exceeded
its eight-minute limit. Exclude all eight samples from performance claims.
The disposable receiver fixture was removed.

**64-byte records in streaming Copy.** A (`2cea0e40`) disabled the APFS
manifest, B (`95ba48e7`) enabled it. Six alternating pairs per shape with
the same streaming protocol and four receiver workers. All 36 independent
inventory and content checks passed. The 20,000-file case issued 120,229
and 80,229 receiver lookups. Paired validation and publication savings were
46.86% and 56.78%. All six pairs improved in both phases, and five improved
through receipt. Median first sends were 164.74 and 165.43 ms. Installation
varied from 1370.24 to 2339.77 ms. The control workloads used individual
lookups in both arms (49,241 wide, 36,267 nested). Treat the gains on
those controls as variation. This run precedes the cancellation and
mixed-link boundary checks.

| Files and shape | Receipt ms A / B | Paired savings | Controller peak MB A / B | Receiver peak MB A / B |
|---|---:|---:|---:|---:|
| 20,000 in 20 groups | 2563.40 / 2237.59 | 13.35% | 9.91 / 9.89 | 11.32 / 11.28 |
| 8,192 in one group | 1144.12 / 1098.74 | 4.40% | 10.79 / 10.79 | 11.98 / 11.94 |
| 4,800 in 960 groups | 1409.59 / 1344.20 | 4.01% | 9.80 / 9.74 | 12.02 / 12.08 |

- 20,000 A: 2581.75, 3155.14, 2964.56, 2545.04, 2487.54, 2403.14.
- 20,000 B: 2330.88, 2197.32, 3020.48, 2277.86, 2072.68, 2013.94.
- 8,192 A: 1124.94, 1020.20, 1148.95, 1161.08, 1139.29, 1173.90.
- 8,192 B: 1108.53, 1036.44, 1088.95, 1118.18, 1081.12, 1110.01.
- 4,800 A: 1507.22, 1378.49, 1411.23, 1413.61, 1407.95, 1348.34.
- 4,800 B: 1324.55, 1290.45, 1419.49, 1432.62, 1363.85, 1282.55.

**Repeat after cancellation and mixed-link checks.** Helpers `65daa440`
and `36edf4a8`, six alternating pairs per shape. All 36 independent checks
passed. The grouped fixture again eliminated 40,000 receiver lookups.
Validation improved in four of six pairs, with median paired savings of
45.58%. Publication saved 7.64%. Only three receipts improved. On the wide
control, which uses individual checks in both arms, installation alone
ranged from 8.873 to 68.557 s. The initial 13.35% receipt gain did not
repeat. The observed savings in validation and the reduction in lookups
justify keeping the bounded manifest for further trials. The overall
speedup under load is unresolved.

| Files and shape | Receipt ms A / B | Paired savings | Controller peak MB A / B | Receiver peak MB A / B |
|---|---:|---:|---:|---:|
| 20,000 in 20 groups | 4708.21 / 5274.66 | −12.01% | 9.94 / 9.95 | 11.27 / 11.46 |
| 8,192 in one group | 35066.17 / 30004.33 | 13.38% | 10.77 / 10.75 | 11.85 / 11.81 |
| 4,800 in 960 groups | 16136.36 / 18067.47 | 3.83% | 9.76 / 9.85 | 12.10 / 11.99 |

- 20,000 A: 3177.24, 8255.49, 4940.56, 4475.86, 5818.17, 2716.32.
- 20,000 B: 4559.24, 6310.48, 6728.53, 5990.07, 2078.00, 2449.66.
- 8,192 A: 70208.05, 36466.78, 33579.36, 33665.56, 40217.24, 11321.92.
- 8,192 B: 62686.13, 56817.85, 16914.75, 16689.52, 43093.90, 9504.44.
- 4,800 A: 21543.70, 17020.00, 11242.10, 20275.92, 15252.72, 8994.10.
- 4,800 B: 19358.40, 24484.47, 17535.91, 18599.03, 14319.91, 8855.33.

### Streaming one million small files

A separate attempt with unique six-byte payloads and helper `3b382064`
failed in the profiler's console formatter before independent verification.
Exclude it from the results. The driver saves the raw output before
formatting the summary and checks the source snapshot before instrumenting it.

Same [six-byte fixture](#physical-thunderbolt-one-million-small-files) and
connected Thunderbolt route, optional rereads off. Each instrumented release
helper was checked byte for byte on both Macs. Each trial approved one
folder, published 1,001,101 entries and 6,000,000 bytes, and reopened the
completed receipt. An independent receiver walk checked every path, type,
file link count, and file's bytes. The check time includes remote scheduling.
Two fresh Quick Mode comparisons had zero changes. After editing one file
on each endpoint the comparison identified exactly two replacements and
their two parent directories. Times are seconds.

| Profiler | Ready | First send | First write | Receipt | Inspected | Independent | Fresh repeats | Edited |
|---|---:|---:|---:|---:|---:|---:|---|---:|
| Interim | 0.295 | 0.321 | 0.026 | 298.114 | 310.621 | 173.860 | 35.976, 43.643 | 45.785 |
| Safety review | 0.319 | 0.352 | 0.033 | 236.108 | 244.055 | 135.933 | 32.367, 33.061 | 33.645 |

First write uses receiver execution as its origin. Ready, first send,
receipt, and inspection use comparison start. The other operations are
timed separately. Interim profiler SHA-256:
`2d0004306f4e21b20b1eec2790df597fd105c34e61e28c6b8bbe7746b2a1066a`.
Controller and receiver peaks were 10.40 and 12.76 MB. The receiver used
7,929 batches and 15,646 `STAT` requests. Installation took 231.782 s,
validation 33.583 s, sealing 0.568 s, publication 11.690 s, and reconciliation
20.128 s. Workers spent 334.353 of 885.423 summed seconds waiting for the
reader. Waits overlap. Preparation met the 2 s goal; receipt and both
fresh comparisons missed their targets.

Safety review profiler SHA-256:
`97630fab2c99c03aef4d3b33c96c19a4f6e80e0e3631f5ad35b867338ab55975`.
Controller and receiver peaked at 10.27 and 12.62 MB. Receiver installation
took 165.067 s across 7,929 batches. Validation took 42.424 s, sealing 0.430 s,
publication 7.753 s, and reconciliation 20.084 s. The receiver issued
15,647 `STAT` requests. Reader waits comprised 399.451 of 643.621 summed
worker seconds. The copy averaged 4,235 files/s through receipt. Both
comparisons found one million Quick Mode matches. The edited pass found
the two expected replacements and their two parent directories. The runs
were separate shared-host samples; the difference cannot be attributed
to a single code change.

### One million unique six-byte files

Single connected Thunderbolt push with the production packed validation
path, before the worker error-handling changes. The profiler used a
44-file source snapshot (`818f6412…`) and matching instrumented helpers
(`ef61560071ff51a7d02c0b40696d099cef04eb4021b08a77d07f7d992521d826`).
The 1,000,000 files held distinct little-endian indices. Setup took
62.831 s. The 1,101 directories and files were all published, totaling
6 MB of logical payload. Optional rereads were off. A fresh inspection
returned the same completed receipt. The independent receiver walk checked
the exact inventory, type, link count, size, mode `0640`, nanosecond mtime,
and all six bytes of every file.

| Measurement | Seconds |
|---|---:|
| Approval from comparison start | 0.311 |
| First send from comparison start | 0.344 |
| First write from receiver execution start | 0.033 |
| Through acknowledgment | 544.448 |
| Through fresh inspection | 574.077 |
| Independent walk, including scheduling | 521.383 |
| Two fresh comparisons | 50.177, 54.299 |
| Edited comparison | 71.926 |

Receiver installation took 425.267 s (78.1% of elapsed Copy), validation
32.684 s, sealing 11.799 s, publication 15.136 s, and reconciliation
59.176 s. Controller and receiver peaks for Copy were 10.26 and 12.53 MB.
The receiver processed 7,929 batches and 15,647 `STAT` requests. Workers
spent 151.822 of 1,630.137 summed seconds waiting for the ordered reader.
These waits overlap and cannot be deducted from elapsed time.

During execution the profiler counted 5,005,507 source and 4,007,775
receiver calls to `scan::lookup`. The counters include different checks
at different times and exclude direct ancestor `statat` calls. Each clean
comparison found one million Quick Mode matches, with 8,102 digest requests
and 1,001,101 source metadata reads. The edited review found exactly the
two changed files and their two parent directories.

At 1,837 files/s this run missed the 33,333 files/s goal. Just the measured
time outside installation was 119.181 s. Some of that work is required for
safe publication. Use matched filesystem controls and count eliminated
operations before assigning a cost to avoidable work. Both Macs were
shared; the different fixture and load preclude a speed comparison with
the cloned-file samples.

### Receiver work above file creation

An isolated release test on the original Mac supplied the real receiver
with complete replies in memory. Each trial created 8,192 files on APFS,
each with a unique six-byte payload. Ten rounds rotated the five variants
and reversed order in paired rounds. The timer covers file installation,
including worker setup and teardown. It excludes source reads, transport,
directory creation, publication, journal work, and the independent checks.
All 150 runs passed: 1,228,800 files checked for exact bytes, length, type,
link count, mode `0640`, nanosecond mtime, device, inode, and ctime. The
test checked directory counts and consumed every supplied response.

The reference uses four workers, preopened parents, exclusive creation,
one positional write, mode and time restoration, descriptor inspection,
and checked close. It omits metadata transfer, ancestor and name checks,
and protocol handling. It also uses a different work assignment. The gap
includes required safeguards and scheduler differences. It cannot establish
how much time could safely be removed from a complete transfer.

| Files per directory | Whisk ms | Reference ms | Paired reference savings | Round-robin pages ms | Consecutive pages ms | Consecutive with separate parent caches ms |
|---:|---:|---:|---:|---:|---:|---:|
| 1,024 | 275.50 | 233.42 | 13.48% | 276.04 | 352.66 | 310.06 |
| 8,192 | 279.23 | 250.82 | 10.51% | 248.78 | 251.09 | 274.10 |
| 32 | 255.99 | 209.14 | 16.50% | 331.78 | 314.49 | 235.77 |

Whisk used four workers sharing one ordered reader per 128-file page.
The three page assignment experiments used four independent readers
across the full run. Assigning consecutive pages kept the 1,024-file
groups together but slowed all ten pairs with a shared parent cache.
Independent caches improved that variant, which still lost to Whisk in
eight pairs. Keep the ordered reader. Source snapshot `8af24449…`.

### Checking published siblings together

Disposable engine-13 builds `b44e8d55…` and `60cbbbaf…` used fresh
loopback SSH connections with a preinstalled helper. Both used streaming
Copy and the same checks before publication. The candidate built a fresh
bounded manifest from the journal to check published single-link regular
files together during final reconciliation. Inspection stayed independent.
The candidate passed 200 enabled library tests including post-rename
edits, disappearance, new aliases, detached parents, and a clean receipt
with matching inspection. All 48 copies passed independent inventory,
byte, mode, link count, inode separation, and timestamp checks.

| Direction and files | Median ms through receipt A / B | Paired receipt savings | Paired reconciliation savings |
|---|---:|---:|---:|
| Pull 8,000 in eight folders | 652.58 / 655.31 | −1.80% | 0.14% |
| Pull 8,192 in one folder | 663.37 / 670.74 | −1.11% | −20.68% |
| Pull 2,000 in 250 folders | 370.03 / 364.38 | 1.36% | 2.44% |
| Push 8,000 in eight folders | 673.02 / 679.23 | −1.88% | Receiver counters unavailable |

The grouped pull cut receiver lookups from 32,131 to 24,131. Both arms
made 129 version requests. Source rechecks overlap receiver work. Cutting
8,000 lookups had little effect on elapsed reconciliation. At 8,192 siblings
the candidate filled its manifest and fell back to individual checks.
Keep the individual checks on published files.

### Directory reader and worker qualification

The development bundle and both installed engine-13 helpers matched
`e766333df3474a15d0f814a74aee27422bdc501c35d82288f1be465b67696116`.
The 91 source files in the qualification snapshot remained unchanged.
Formatting, both strict Clippy configurations, rustdoc, Rust tests, both
Linux cross-checks, the CLI and examples, JSON, SSH, TLS, standalone Mac
tests, the APFS image, packaging, and signature checks passed. The first
Mac passed 203 Swift release tests with 13 environment skips. Both Macs
passed all 11 physical tests as controller, with separate receiver checks.

A connected 20,000-file push took 0.189 s to review, 4.763 s through
receipt, and 4.984 s through inspection. Independent verification took
0.904 s. Fresh comparisons took 0.545 and 0.696 s with no changes, then
0.602 s with four expected changes after two edits. A separate loopback
workspace run reported first progress at 10.96 ms, bytes at 71.01 ms,
receipt at 236.51 ms, and refresh at 261.43 ms. After 2,048 files, private
cleanup took 63.07 ms on push and 53.30 ms on pull.

The second Mac passed five runs of the 199 enabled library tests, the
32 approved Copy, 20 approved sync, and 13 comparison tests, and strict
profiling Clippy. All 91 source files in the snapshot remained unchanged.
Release cancellation tests passed the independent cleanup checks, but
latency varied under shared load. At 2,048 private files the three cleanup
times were 148.409, 153.829, and 1067.752 ms. At 32,768 they were 7673.393,
6999.870, and 2922.310 ms. These intervals include checked removal.

### Source work above opening and reading files

An isolated release test (`dc42918c…`) on the original Mac read the
same 8,192 warm APFS files per layout, each with a distinct six-byte
payload, mode `0640`, and a known nanosecond mtime. Ten rounds rotated
the five variants and reversed order within pairs. Each timed pass used
one source thread and wrote to memory. All 150 passes matched the
expected bytes, including the complete encoded response for the three
variants that emitted frames. After each layout the test reopened every
source and checked its version and contents. Times are medians in ms.

| Files per directory | Basic read | Checked read | Payload reply | With parent checks | Full `DATA` handler |
|---:|---:|---:|---:|---:|---:|
| 1,024 | 94.99 | 111.28 | 138.71 | 153.35 | 240.06 |
| 8,192 | 99.14 | 121.26 | 147.47 | 170.19 | 241.18 |
| 32 | 94.01 | 110.37 | 144.06 | 159.98 | 231.78 |

The basic read starts with an open parent and uses a no-follow open,
descriptor version check, positional read, and checked close. The checked
read also checks the name and version around the read. The payload path
handles extents, captures portable metadata, and writes the full reply.
The fourth variant also resolves each parent through checked ancestors.
The last variant runs the source command loop with prebuilt requests and
an exact ordered authorization callback. This adds root revalidation,
decoding, scope checks, and authorization. That last increment cost a
paired median 8.34–8.91 microseconds per file. The reference omits several
necessary checks. This trial excludes discovery, network I/O, receiver
work, publication, and recovery. Source and destination work overlap;
these samples cannot be added to the receiver timings.

On the grouped layout, the paired median difference from the respective
basic reference was 17.04 microseconds per file at the source and 4.07 at
the receiver. A 30-second million-file job needs an average interval of
30 microseconds per completed file across the whole pipeline. Even with
the replies in memory the original Mac's four-worker receiver averaged
33.63 microseconds per file on its median run. The source took 29.30
microseconds per file sending to memory. Both leave little room for the
remaining work on that Mac.

**Rechecking the source root.** A separate loopback SSH candidate used
Darwin `getattrlist` with `FSOPT_NOFOLLOW_ANY`, directory type, device,
inode, link count, flags, and user read access on streaming `DATA`
requests. Intermediate and final symlink substitution, an absent root,
a replacement directory, and withdrawn read permission all stopped the
test. Passing those checks does not establish equivalent behavior for
every access policy. All 200 enabled library tests and 48 independent
Copy checks passed with builds `b44e8d55…` and `94d20670…`. Controller
median peak remained within 10.37 MB. Paired receipt times regressed
14.43% on the grouped 8,000-file pull, 2.90% on push, 1.95% on the
8,192-file wide pull, and 0.54% on the 2,000-file nested pull. Keep
the existing live directory open and descriptor check.

An isolated follow-up (`5beb14f9…`) held the full payload and checked
parent path constant across 150 passes. Every encoded reply matched
the reference. Each column shows median ms for 8,192 files over ten
rotating rounds. The first column omits the endpoint check for timing
only. The last column includes command decoding and ordered authorization.

| Files per directory | Checked parent only | With live root open | With `getattrlist` | Complete `DATA` loop |
|---:|---:|---:|---:|---:|
| 1,024 | 150.71 | 210.51 | 242.39 | 216.06 |
| 8,192 | 151.11 | 209.06 | 236.75 | 211.27 |
| 32 | 157.28 | 216.08 | 244.17 | 217.96 |

The live root check cost a paired median 7.13–7.25 microseconds per
file. The rest of the command loop added 0.24–0.30 microseconds. A
separate open with the same Darwin flags and inline identity checks
took 211.13, 209.97, and 216.78 ms respectively. `getattrlist` was
slower than the production check in all 30 pairs.

### Releasing the mixed file reader after the last frame

Two disposable release builds (`b44e8d55…` and `0f6fe2ae…`) used four
workers, streaming Copy, and a preinstalled helper on fresh loopback
SSH connections. The candidate released the reader after a complete
large file reply with ordinary metadata. It allowed another worker to
read during metadata application, close, and final checks. Large attribute
blocks and resource forks kept the lock. Engine rereads were off.
All 199 enabled library tests and 48 independently checked copies passed.
Fresh inspections matched the receipts. Each row shows six alternating
pairs. Memory is median controller peak.

| Direction and payload | Receipt ms A / B | Paired savings | Peak MB A / B |
|---|---:|---:|---:|
| Pull 1,000 mixed, 200 MB | 568.31 / 565.91 | 2.05% | 12.32 / 12.33 |
| Push 1,000 mixed, 200 MB | 568.47 / 564.35 | −0.13% | 9.40 / 9.57 |
| Pull 4,000 small | 408.35 / 412.25 | −1.34% | 9.71 / 9.71 |
| Push 4,000 small | 413.20 / 416.24 | −0.54% | 7.92 / 8.05 |

Mixed pull installation saved 1.70% and summed worker waits fell 2.58%.
Keep the existing lock through the streaming install.

### Grouped source checks

Disposable builds `b44e8d55…` and `66edeced…` used fresh loopback SSH
connections and preinstalled matching helpers. In the candidate, a bounded
request carried a common parent and sorted single-link file versions. The
source checked the attached parent around a fresh APFS enumeration and
checked missing names individually. Both validation and reconciliation
used this path. All 200 enabled library tests and 48 independent Copy
checks passed. Missing, edited, and multiply linked files and cancellation
were exercised separately. This experimental request is outside engine-13.

| Direction and files | Paired validation savings | Paired reconciliation savings | Paired receipt savings |
|---|---:|---:|---:|
| Pull 8,000 in eight folders | 40.78% | −8.78% | −3.44% |
| Pull 8,192 in one folder | −3.54% | −19.26% | −2.91% |
| Pull 2,000 in 250 folders | −2.17% | −1.63% | −2.30% |
| Push 8,000 in eight folders | — | — | 3.20% |

Grouped version requests fell from 129 to 21 and source lookups on push
from 40,047 to 24,047. Grouped pull validation fell from 38.18 to 22.89 ms,
but reconciliation rose from 41.00 to 44.44 ms. A larger request can
delay the first handoff to the overlapping reconciliation worker. Keep
the 128-entry final check.

**Validation only.** Candidate `92e6d9ea…` kept ordinary final checks
and required a run of at least 64 eligible siblings before gathering
more rows. All 200 enabled library tests and 48 independent checks passed.
Grouped requests fell from 129 to 75 and source lookups from 40,047 to
32,047. Grouped pull validation took 39.32 / 22.01 ms, improving in all
six pairs (43.82% paired savings). Reconciliation changed by 0.23%.
Grouped pull and push receipt savings were −0.66% and 3.52%. The wide
and nested controls had unchanged request and lookup counts, with 5.15%
and 7.42% paired receipt savings. Controller median peaks were at most
10.79 MB. The phase improvement repeated, but total savings on the
intended case were within control variation.

### Manifest capacity on the physical bridge

Increasing the private streaming manifest from 4,096 to 8,192 files kept
the 262,144-byte name cap. Instrumented release helpers `05ca17aa…` and
`2c79491a…` passed 36 independent checks of inventory, contents, mode,
link count, and nanosecond mtime. Every reinspection matched its receipt.
Each shape had six alternating pairs on the same pinned Thunderbolt login.

| Shape | Receiver lookups A / B | Median receipt ms A / B | Paired receipt savings |
|---|---:|---:|---:|
| 20,000 in 20 groups | 80,229 / 80,229 | 3632.62 / 2608.83 | 15.18% |
| 8,192 in one group | 49,241 / 32,857 | 1277.97 / 1188.24 | 10.96% |
| 4,800 in 960 groups | 36,267 / 36,267 | 1683.18 / 2619.99 | −33.75% |

Only the 8,192-file workload crossed the original capacity. Five of six
receipts improved. All six validation and publication intervals improved,
with paired savings of 42.00% and 52.16%. Median receiver peak rose from
11.78 to 12.00 MB. Both controls used unchanged lookup paths. Their
receipt times moved in opposite directions under shared load. The nested
control missed the regression limit. Retain the 4,096-file cap pending
replication.

### Private manifests for reviewed folder Copy

In a separate physical Thunderbolt trial, both arms performed the full
inventory review. Candidate `42e53e2a…` applied the streaming manifest
checks to eligible private trees. Baseline `9f027813…` checked each
private file individually. All 36 copies passed receipt reinspection
and independent inventory, data, link count, mode, and mtime checks.
Each shape used six alternating pairs with the same pinned login.

| Shape | Receiver lookups A / B | Receipt ms A / B | Paired savings |
|---|---:|---:|---:|
| 20,000 in 20 groups | 120,220 / 80,220 | 4346.93 / 3113.31 | 20.48% |
| 8,192 in one group | 49,232 / 49,232 | 2338.94 / 1731.51 | 23.23% |
| 4,800 in 960 groups | 36,258 / 36,258 | 1951.62 / 2024.99 | −0.76% |

All six grouped receipts improved. Paired validation and publication
savings were 35.62% and 25.75%. Grouped controller and receiver median
peaks were 10.16 / 9.96 MB and 11.37 / 11.32 MB respectively. The wide
control still used individual checks and its installation time improved
31.08%. That variability limits attribution of the total improvement.

**Same sealed trees.** A local APFS test (`0a7cefe0…`) isolated the
last descendant check before publication. Both arms read the same
checksummed store and rechecked the same two private trees, each with
8,192 regular files. Twelve alternating pairs per layout gave 96 passes.
The test checked lookup counts on each pass and independently checked the
directories, versions, and file bytes after each layout. Both arms then
accepted the untouched tree and rejected a same-length edit in the other.

| Files per directory | Lookups A / B | Median check ms A / B | Paired savings |
|---:|---:|---:|---:|
| 1,024 | 16,402 / 18 | 40.94 / 19.66 | 52.93% |
| 64 | 16,642 / 258 | 53.98 / 34.92 | 34.66% |
| 32 | 16,898 / 16,898 | 60.99 / 60.79 | 0.50% |
| 8,192 | 16,388 / 16,388 | 40.98 / 41.80 | −1.96% |

The two eligible layouts improved in 23 of 24 pairs. The controls kept
individual checks. The timer excludes installation, the rename, journal
writes, and receipt reconciliation.

**Loopback SSH.** Builds `b44e8d55…` and `c96773f2…` repeated the reviewed
Copy comparison with fresh connections and a preinstalled helper. All 201
enabled library tests passed, including reviewed withdrawal and edits after
activation. All 48 copies passed independent checks, and each fresh
inspection matched its receipt. Six alternating pairs per row.

| Direction and files | Receipt ms A / B | Paired savings |
|---|---:|---:|
| Pull 8,000 in eight folders | 700.89 / 663.05 | 5.58% |
| Push 8,000 in eight folders | 703.06 / 701.17 | 0.63% |
| Pull 8,192 in one folder | 689.38 / 662.02 | 3.54% |
| Pull 2,000 in 250 folders | 428.00 / 425.68 | 0.34% |

The grouped pull avoided 16,000 receiver lookups. Its paired validation
and publication savings were 23.38% and 38.34%. Lookups were unchanged
on both pull controls. Paired publication time on the nested control
regressed 12.29%, although its receipt did not.

**Thunderbolt repeat.** Builds `f7690489…` and `6cfeaa33…` ran another 36
independently checked copies while other jobs loaded the second Mac. In
the grouped case the paired validation and publication savings repeated at
42.36% and 49.28%, and the receipt improved 18.95%. The two controls do not
use the changed check, yet their paired receipts regressed 17.28% (wide)
and 52.73% (nested), driven by installation time. That variation is as large
as the measured gain. Keep individual checks for reviewed copies until a
repeat on idle Macs passes its controls.
