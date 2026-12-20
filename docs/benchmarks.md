# Benchmarks

GB and MB use powers of 1,000. GiB and MiB use powers of 1,024. Timings are specific to the machine, fixture, cache state, and build.

## Reviewed local folders on Apple M5

Development build `e66846e`, optimized Rust CLI, internal APFS, both folders on the same volume. Each interval starts before process launch and ends after exit. Preview captures JSON. Apply includes a fresh comparison, locking, staging, journal writes, publication, and cleanup. The combined timer includes both invocations with automatic approval. Verify and a subsequent unchanged Compare are separate runs. There is no network, UI, user dwell, cache eviction, or explicit durable-media barrier in these timings.

| Fixture | Preview | Apply | Preview through Apply | Verify | Unchanged Compare |
| --- | ---: | ---: | ---: | ---: | ---: |
| 2,000 × 128 B additions | 10.09 ms | 295.80 ms | 305.68 ms | 97.94 ms | 9.21 ms |
| Same plus 32 MiB | 9.94 ms | 297.99 ms | 307.93 ms | 103.37 ms | 9.35 ms |
| 2,000 replacements | 10.48 ms | 375.23 ms | 385.86 ms | 87.66 ms | 8.56 ms |

Medians of five, calculated per column. To reproduce additions, distribute random files round-robin across 40 folders. Start with an empty destination each time. For replacements, start with 2,000 occupied names in one directory and replace each source file with fresh random data of 128, 129, 130, 131, and 132 bytes in successive trials. Run `sync --json`, `sync --apply ID`, and `verify` on the same pair. Independently check names, bytes, modes, and nanosecond mtimes outside the timers. APFS can clone whole files here. These results do not predict throughput between drives or Macs.

The initial development implementation took 1,365 ms to apply the small additions. Descriptor-relative checks reduced that median to 438 ms, then four staging workers to 311 ms. Reusing source parent handles during staging and avoiding repeated alias checks on identical inventories brought it to 292 ms. With 2,000 files under ten nested directories, the last change reduced median Apply from 738.52 to 607.65 ms. With one size change among 10,000 files, it reduced Apply from 75.47 to 63.68 ms. Both cases used five runs. Each publication still reopens its parent chain.

For identical 256 MiB regular files, seven warm Verify runs took 25.79, 24.83, 24.78, 24.57, 24.71, 24.50, and 24.39 ms (median **24.71 ms** for both files). Two preceding XXH3-128 builds measured 22.88 and 24.62 ms, and the initial SHA-256 prototype measured 94.17 ms. The isolated single-file warm read comparison measured XXH3-128 at 18.80 ms (14.28 GB/s), AWS-LC SHA-256 at 90.64 ms (2.96 GB/s), and BLAKE3 at 118.13 ms (2.27 GB/s). Only XXH3-128 is used for folder checksums.

**Copy control.** Ten alternating runs per build to an absent root, including first launches, measured 80.49 ms at `b47332b` versus 82.33 ms in development for the small fixture and 94.52 versus 83.69 ms for mixed. Mixed results varied widely (76–115 ms); there is no consistent Copy speedup. Copy needs only one top-level publication for this fixture. Reviewed Sync installs changes individually inside an existing folder.

## Direct TLS versus SSH over Thunderbolt

Two Apple silicon Macs connected by Thunderbolt Bridge copied the same **1 GiB random file**. The table shows medians of five complete CLI runs per direction and transport, using decimal GB/s. The baseline is the phase 5 release build from `737561f`. The phase 6 release build selected direct TLS automatically. Both modes used one SSH login and AES-128-GCM encryption.

| Direction | SSH only | SSH control + direct TLS 1.3 | Speedup |
| --- | ---: | ---: | ---: |
| Push | 1.49 GB/s (720 ms) | **2.58 GB/s (416 ms)** | 1.73× |
| Pull | 1.44 GB/s (747 ms) | **2.23 GB/s (481 ms)** | 1.55× |

[All 20 trials](direct-trials.csv) passed SHA-256 verification. Direct pushes ranged from 2.41 to 2.62 GB/s and pulls from 1.70 to 2.44 GB/s. The runs measure buffered file copies on this pair of Macs. They include login, handshakes, copying, publication and exit. They exclude initial helper installation, checksum verification and durable flushing.

To repeat, target the peer's link-local IPv4 address on the bridge. Check the route and interface byte counters. Use a separate disposable home for each build's helper, warm both installations and alternate which executable runs first each round. Push the fixture to a fresh target, compare SHA-256 remotely, pull it to another fresh target and compare locally. Time each invocation separately and check `-v` for the actual transport. Bridge counters can count outgoing traffic twice, so rates use file bytes. To compare both paths using just the current build, set `WHISK_TRANSPORT=ssh` or `WHISK_TRANSPORT=direct`.

## SSH performance

### Thunderbolt Bridge between two Macs

Two Apple silicon Macs connected by a Thunderbolt cable copied random files over SSH. Each cell is the median of three runs in MB/s. The 1 GiB runs used the existing SSH configuration, which negotiated AES-128-GCM without compression. Whisk selected one channel automatically. For the separate 512 MiB comparisons the test selected the cipher and compared one channel with four.

| File size | Cipher | Channels | Push MB/s | Pull MB/s |
| --- | --- | ---: | ---: | ---: |
| 1 GiB | AES-128-GCM | 1 (auto) | 1442.9 | 1179.6 |
| 512 MiB | AES-128-GCM | 1 | 1084.6 | 979.6 |
| 512 MiB | AES-128-GCM | 4 | 779.4 | 699.6 |
| 512 MiB | ChaCha20-Poly1305 | 1 | 443.9 | 429.2 |
| 512 MiB | ChaCha20-Poly1305 | 4 | 432.5 | 411.8 |

The test explicitly bound SSH to the Thunderbolt Bridge, used the peer's link-local IPv4 address with its existing host key, and checked the route and interface counters. That earlier build required manual interface selection. The [30 hardware trials](thunderbolt-trials.csv) record the counter deltas as evidence of traffic on the bridge. Rates use file bytes divided by elapsed time, since interface counters can include duplicate accounting and unrelated traffic.

For each pair, push to a fresh temporary path on the peer, verify SHA-256 there, pull to a new local path and verify SHA-256 again. All 30 copies matched. Timing includes a fresh login through CLI exit with a previously installed temporary helper. It excludes initial provisioning and checksum verification. Reads may come from cache and publication does not force a durable flush. These are application transfer rates for these machines and files.

### Loopback test environment

These are loopback tests on one Apple silicon Mac with OpenSSH 10.5p1. All rates below are median **MB/s of file content** from three complete transfers. The timer includes a fresh SSH login, helper reuse, setup, transfer, publication and process exit. Every Whisk result passed an independent byte comparison outside the timer. The operating system could cache files. There was no durable flush.

### Latency and encryption

One 256 MiB file of random bytes, SSH compression off. The default test configuration negotiated ChaCha20-Poly1305. AES rows used AES-128-GCM in the disposable SSH config. Whisk leaves cipher selection to OpenSSH.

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

At 20 ms, removing file I/O and Whisk's framing from a single channel changed little. Four channels delivered about 2.9 times the throughput in both directions. Eight helped further at the cost of more processes and sessions. At low latency, cipher choice had the largest impact. The 64 MiB tests below show why using extra channels on every copy can waste time.

Raw SSH sent a 256 MiB stream of zeros from memory to a remote byte counter on push and from a remote zero source to the null device on pull. Each direction used the same SSH server and host-key verification as Whisk. The latency model delayed TCP data in each direction by 10 ms in a user-space proxy, which adds scheduling and copying overhead of its own. These measurements do not establish the speed of a physical network, Thunderbolt cable or external disk.

### SSH compression

Each pair below shows the rate with SSH compression **off → on**. The fast-link inputs were 64 MiB of synthetic access logs and about 64 MiB of gzip-compressed random data. The last test used 16 MiB of logs with a simulated 100 Mbit/s limit and 20 ms added round trip. Compression can make the original file rate exceed the wire rate.

| Fixture | Channels | Push MB/s | Pull MB/s |
| --- | ---: | ---: | ---: |
| Loopback text | 1 | 328.8 → 188.0 | 304.1 → 190.5 |
| Loopback gzip | 1 | 341.7 → 66.0 | 340.3 → 65.9 |
| 20 ms text | 4 | 102.0 → 88.5 | 108.2 → 97.8 |
| 20 ms gzip | 4 | 99.8 → 47.7 | 115.2 → 50.3 |
| 100 Mbit/s text | 4 (auto) | 9.4 → 28.5 | 9.8 → 32.8 |

The single-channel loopback gzip push spent 0.14 client CPU seconds without compression and 0.98 with it. The limited text push took 1.79 seconds without compression and 0.59 with it, while client CPU time rose from 0.07 to 0.11 seconds. Enable compression per host when the workload benefits. The [trial data](ssh-trials.csv) includes both directions, wall time and CPU seconds for the client processes only. Server CPU and proxy work are excluded from that CPU counter.

### Reproduction

Run as an ordinary user with Python 3, OpenSSH client and server tools, and about 1 GiB of temporary space. The server binds to loopback with temporary keys and a disposable home. The three benchmark commands print CSV, each with its own header.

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
| Small tree plus 256 MiB | 696.2 ms | 395.5 ms | 1.76× | 426.2 ms |
| One 256 MiB file | 75.0 ms | 74.9 ms | 1.00× | 260.6 ms |

Each CLI result passed a recursive byte comparison and link checks or a single-file `cmp`. These are short, buffered, same-filesystem copies. Cache state was uncontrolled. The single-file results show no meaningful change. No trial includes an explicit durable flush.

### Isolating the receiver

Run the [benchmark](../src/receiver/bench.rs) with disposable storage and room for the input tree, an in-memory archive, and a fresh output tree. The command runs 180 trials including warm-ups.

```sh
cargo test --locked --release --lib receiver_matrix -- --ignored --nocapture
```

For each fixture the encoder produces a single in-memory tar/PAX archive. The receiver reads identical bytes on every replay. Timing includes staging, writes, metadata, links, and publication. The full-copy mode also runs the parallel sender and the 16 MiB ring. It calls the library directly, excluding CLI startup. Each row reports medians in milliseconds from four measured rounds after one warm-up, alternating ascending and descending order.

| Workload | Mode | 1 writer | 2 writers | 4 writers | 8 writers |
| --- | --- | ---: | ---: | ---: | ---: |
| 8,192 small files plus links | Replay | 475.9 | 313.3 | 218.8 | 251.0 |
| 8,192 small files plus links | Full copy | 511.9 | 354.9 | 271.2 | 301.0 |
| Small tree plus 256 MiB | Replay | 506.7 | 339.6 | 253.1 | 279.8 |
| Small tree plus 256 MiB | Full copy | 595.4 | 421.3 | 366.6 | 361.7 |
| One 256 MiB file | Replay | 29.6 | 28.0 | 27.0 | 29.1 |
| One 256 MiB file | Full copy | 37.0 | 38.4 | 37.8 | 37.8 |

The writer limit counts the decoder. Four writers won both small-file tests and the mixed replay. Eight saved very little on the full mixed copy, so Whisk uses four. A single large file bypasses the queues at every setting. The differences in that row reflect run-to-run variation.

### Buffer capacity

The same benchmark compares complete copies with four writers and 1 MiB ring blocks. Timings are in milliseconds.

| Workload | 2 MiB | 4 MiB | 16 MiB | 32 MiB |
| --- | ---: | ---: | ---: | ---: |
| 8,192 small files plus links | 275.3 | 279.3 | 290.4 | 296.1 |
| Small tree plus 256 MiB | 330.4 | 358.0 | 339.2 | 330.4 |
| One 256 MiB file | 38.0 | 37.4 | 36.2 | 37.7 |

The smallest ring did well on the trees. The 16 MiB ring had the lowest median for a single large file. Whisk retains 16 MiB for burst capacity. The extra memory at 32 MiB showed no consistent benefit.

The [raw trials](receiver-trials.csv) include the serial baseline, the initial parallel experiment, the final tuning sweep, and the separate CLI comparison. Round zero is warm-up. In the tuning sweep, `receive` and `copy` vary the writer limit. `ring` varies the capacity. After each run the benchmark compares file bytes, directory contents, modification times, modes, symlink targets, and hard-link identity. The last column records this time separately.

## Local integration check

On Apple silicon running macOS, compare the original binaries from commit `6c0b7e9` with the shared Rust implementation. Both historical builds used `cargo build --release --locked --bins`. To build the current examples, use `cargo build --release --locked --examples` and look in `target/release/examples/`. Warm up each command once, then run ten trials per binary, alternating the order of each pair. These are wall-clock medians including process startup, with output sent to the null device. Lower times are better.

| Workload | Original | Shared implementation | Change |
| --- | ---: | ---: | ---: |
| `ptar -j 8`, small files | 73.38 ms | 71.11 ms | −3.1% |
| `ptar -j 8`, mixed tree | 78.41 ms | 78.99 ms | +0.7% |
| `ring -b 1m -m 16m`, 256 MiB file | 20.55 ms | 20.98 ms | +2.1% |

The ranges of the paired runs overlap for all three workloads. These short tests show similar performance on this fixture. Longer trials on representative disks are needed to resolve differences of a few percent. A separate comparison of the two mixed-tree tar outputs found identical bytes.

To recreate the workload, make a disposable `tree/small` with 64 numbered directories. In each directory, write 128 numbered files of 1,024 plus the zero-based file index in bytes. The mixed tree adds a 256 MiB file, one hard link to the first small file, and a relative symlink to another small file. Use a repeating sequence of bytes from 0 to 255. Run both builds on the same unchanged fixture.

Three local `whisk` copies of the mixed tree (8,261 entries and 277,344,256 file bytes) took **0.774, 0.751, and 0.611 seconds** through publication. The median was **0.751 seconds**. Each run used a fresh target on the same filesystem. A recursive comparison, hard-link identity check, and symlink target check passed after every run. These checks and durable media flushes are outside the transfer timing.

## External SSD and transport experiments

The following macOS measurements come from a separate workload on December 16, 2026. Use the commands below to run the same stages on your own data.

### Run a comparison

Use a stable directory outside the checkout. Set `PTAR_TREE` relative to `PTAR_BASE`, which defaults to the working directory. The first two modes discard output. The backup mode needs a separate existing output directory with enough room for an archive. It allocates a 2 GiB ring.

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

The destination was a SanDisk Extreme 55DD on APFS over 10 Gbit/s USB. Two buffered sequential writes of 32 GiB reached 908.3 and 909.4 MB/s. The pipeline used eight workers, one multithreaded zstd process, and a 2 GiB ring with 1 MiB blocks.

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
| Compressed through dd, 64 KiB input and 1 MiB output | 66.75 |
| Same with 8 MiB output | 69.59 |
| Compressed through a 2 GiB ring, 1 MiB blocks | 55.762 |
| Same with an 8 GiB ring | 58.591 |

With the 2 GiB ring, the writer waited 28.495 seconds for data and the reader waited 3.158 seconds for space. At 8 GiB the queue peaked at 3,973 of 8,192 blocks. The reader never waited for space, yet the writer still waited 31.746 seconds. That pointed to file reads as a useful place to try parallelism.

The two tar implementations emitted different byte counts. Compare restored trees across implementations. The measured times also reflect differences in headers, compression settings, and buffering.

## Thunderbolt transport baseline

A separate two-Mac experiment used system tar and a single uncompressed TCP stream over Thunderbolt Bridge. The Rust tools have no end-to-end network measurement here.

| Experiment | Observed result |
| --- | --- |
| iperf3, one completed TCP stream | 36.7 Gbit/s sent, 36.6 received |
| iperf3, eight streams | 36.9 Gbit/s sent, interrupted |
| 4 GiB zeros, pv and nc | 281 MiB/s |
| 8 GiB zeros, pv and socat, 1 MiB blocks | 3.17 GiB/s |
| 16 GiB zeros, socat without pv | 4.67 GB/s at sender |
| Mac tar on a small-file tree to null | 9.350 s default, 1.727 s without Mac metadata, 0.996 s with xattrs and ACLs disabled too |
| System tar and socat, Mac to Mac | 96.67 GB counted by the sender interface in about 53 active seconds, approximately 1.82 GB/s |

The interface counts include other traffic and exclude idle samples outside the transfer window. The reported rsync dry run matched in the forward direction. The raw TCP experiment offered neither authentication nor encryption. See the [design](design.md) for the proposed SSH path.

## Automatic Thunderbolt selection by hostname

Two Apple silicon Macs, December 16, 2026. SSH chose a separate IPv6 interface for the hostname. Whisk bound both sides of the TLS payload to the physical Thunderbolt Bridge using IPv4. Each row is a fresh CLI invocation in each direction, including login and receiver acknowledgment, reusing a compatible helper. The 1 GiB input repeats a random 1 MiB block. These are warm-cache end-to-end rates in decimal GB/s, with no compression. Each transfer was verified separately with SHA-256 and interface counter deltas. The bridge may count outgoing bytes more than once, so rates use file length and wall time.

| Trial | Push | Pull |
| --- | ---: | ---: |
| 1 | 2.359 | 2.024 |
| 2 | 2.339 | 2.131 |
| 3 | 2.293 | 2.203 |
| 4 | 2.294 | 2.085 |
| 5 | 2.353 | 2.212 |
| Median | **2.339** | **2.131** |

These are the final protocol 5 runs. Two earlier development runs using the same fixture had medians of 2.396 and 2.444 GB/s on push and 2.355 and 1.981 GB/s on pull. Different data, storage or cache conditions may give different results.

Reproduce with `cargo build --release --locked` and `python3 -B scripts/check-bridge.py HOSTNAME` on Macs with SSH configured, an active cable and sufficient temporary storage. This also exercises small files, forced SSH, the 8 MiB boundary, and conflicts. The normal SSH helper installation or upgrade applies.

## PairSync Update over Thunderbolt

On the same two Macs, each new folder contained one 256 MiB file made from a repeated random 1 MiB block plus a small file. Each cell is the median of three runs. The timer includes rechecking the preview, staging the large file, exclusive publication and the remaining rsync work. Initial preview, recovery preparation and final checksum verification ran outside the timer. Each run passed verification and the test also exercised Undo.

| Engine | Push time | Pull time |
| --- | ---: | ---: |
| Four SFTP connections | 0.705 s | 0.693 s |
| Whisk with direct TLS | 0.428 s | 0.412 s |
| Speedup | **1.65×** | **1.68×** |

These numbers describe the transfer step within PairSync. The standalone CLI table measures a different workload.

## Multi-source copies over a 40 Gb/s Thunderbolt Bridge

Both Macs reported a 40 Gb/s connection. Five-second iperf3 runs bound to the bridge measured 4.710 GB/s push and 4.707 GB/s pull with one TCP stream. Four streams reached 4.701 and 4.709 GB/s. These are receiver rates from memory to memory. The nominal link rate is 5 GB/s.

### Four large files

Each run copied four 512 MiB files to an existing directory. Each file repeated its own random 1 MiB block. One process took all four paths. The two-process and four-process trials divided those same paths evenly among independent commands. Each used the SSH hostname, negotiated direct TLS over Thunderbolt, and emitted JSON progress.

| Concurrent Whisk processes | Push | Pull |
| ---: | ---: | ---: |
| 1 | 2.990 GB/s | 2.609 GB/s |
| 2 | 2.901 GB/s | 2.728 GB/s |
| 4 | 2.717 GB/s | 2.682 GB/s |

Medians cover three trials each, from launching the first process through exit of the last. Each direction passed an independent SHA-256 comparison of every file. The extra processes modestly improved median pull throughput and reduced push throughput. Independent processes also repeat setup and have separate publication boundaries.

### A folder and three files

The mixed batch held 4,096 random 128 KiB files in 32 subdirectories, one empty directory, a symlink, a hard link across selected roots, a three-byte hidden file, and a 512 MiB random file from a second parent. Whisk reported 4,099 file paths, 4,134 entries, and 1,073,741,827 payload bytes. The destination contained only the selected items.

| Single Whisk invocation | Push | Pull |
| --- | ---: | ---: |
| Direct TLS, hostname | 1.945 GB/s | 1.099 GB/s |
| Four SSH channels, bridge address | 0.885 GB/s | 0.835 GB/s |

The mixed test alternated transports for three rounds with the same source. Bridge interface counters confirmed the cable carried the payload. Direct TLS used an existing destination for push and a new destination for pull. SSH used the reverse layout. These are end-to-end workload measurements. In six additional rounds with freshly generated fixtures, direct TLS medians were 2.268 GB/s push and 1.951 GB/s pull.

The mixed and fresh runs use Whisk's elapsed time through publication and acknowledgment, with JSON progress enabled. Independent verification compared names, modes, nanosecond modification times, SHA-256 content hashes, link targets, and hard-link groups. A first-install check exposed an installer mask affecting symlink permissions. Two fresh installations passed the same comparison after restoring the account's mask before starting the helper. [Individual trials](multi-source-trials.csv) include separate verification times. All copies use buffered I/O without a durable flush.

## Encrypted Thunderbolt transfers with a connected SSH session

Two Apple silicon Macs copied four files in one Whisk command on December 17, 2026. The 40 Gb/s bridge sustained about 4.71 GB/s in the raw TCP test. Whisk 0.2.0 reached **4.21 GB/s** on the median of three 6 GiB pushes with an authenticated SSH connection on the bridge. A separate thread for socket writes measured 4.214 GB/s in the same series. That difference did not justify the extra thread.

With the final receiver build on both Macs, all three 6 GiB pushes with SSH connected exceeded 4 GB/s. In the same alternating comparison, the release median was 4.125 GB/s. Separate 8 GiB runs measured standalone CLI performance including login.

| Push setup | Trial 1 | Trial 2 | Trial 3 | Median |
| --- | ---: | ---: | ---: | ---: |
| 6 GiB, existing SSH connection over Thunderbolt | 4.150 | 4.125 | 4.238 | **4.150 GB/s** |
| 8 GiB, fresh SSH login by hostname | 3.928 | 3.984 | 4.084 | **3.984 GB/s** |

### Receive buffering

At 4 GB/s, 2 MiB of queued data covers about half a millisecond of disk stalls. The receiver can continue decrypting for about 16 ms with 64 MiB. Each row shows the median of three pulls per configuration, alternating builds on the two Macs.

| Total payload | Release, 2 MiB | 16 MiB | 64 MiB | 128 MiB |
| --- | ---: | ---: | ---: | ---: |
| 3 GiB | 2.632 GB/s | 3.098 GB/s | **3.493 GB/s** | — |
| 6 GiB | 2.470 GB/s | — | **3.160 GB/s** | 3.174 GB/s |

The 64 MiB queue improved median pull speed by 33% and 28% for these workloads. The larger queues used 1 MiB blocks. The release used 256 KiB blocks. Only receivers on verified Thunderbolt routes use the larger queue. The sender, TLS settings, archive, and wire protocol are unchanged.

### Measurement details

[Trial data](encrypted-trials.csv) includes the exploratory runs and slower results. Each file repeats its own random 1 MiB block without compression. Each invocation ran with JSON progress and four source paths, a fresh destination, and a matching helper in an isolated remote home. The timer ran from process launch through receiver acknowledgment and process exit. Each copy passed an independent SHA-256 check of all four files outside the timer. Bridge byte counters and the negotiated route confirmed that TLS 1.3 with AES-128-GCM carried the payload over the cable. These are buffered file copies without a forced disk flush.

- **fresh** includes SSH login by hostname. **shared** uses an existing SSH session to the hostname. **bridge** uses an SSH session already connected over the cable, as in PairSync. All three include TLS setup. PairSync's comparison and final verification are separate from this measurement.
- **release** is the signed 0.2.0 CLI. **candidate** enables the 64 MiB queue on verified bridges. The queue trials set the capacity directly. Other experiments tested socket read-ahead, sender timing instrumentation, a separate socket writer, file preallocation, and smaller TLS writes.
- For the pull comparisons we pushed a fixture once, verified it, removed the local source, and pulled repeatedly to fresh paths. The round-trip series retained both local copies during each pull. Local storage was 98% full before testing and had about 11 GiB free with both copies present. That series measured 3.398 GB/s push and 1.737 GB/s pull. Background activity and storage conditions varied between series.

For context, a separate local test wrote four 1 GiB files in 1 MiB blocks at 5.129, 5.455, and 4.360 GB/s. Immediate cached reads reached 30.377, 28.432, and 27.998 GB/s. One preliminary harness run blocked the SSH configuration query and fell back to SSH payload transport. We stopped it, fixed the harness, and required a verified Thunderbolt route for every timed copy.

## Large file headers over Thunderbolt

On December 17, 2026, two Apple silicon Macs tested the PAX size override with an optimized sender and an existing WHISK-7 receiver. Both tests pushed a single synthetic file through PairSync over a verified Thunderbolt route with SSH already connected. Each result is one run.

| Test | Bytes | Copy time | GB/s |
|---|---:|---:|---:|
| Whisk selection stream | 19,263,858,688 | 4.454 s | 4.33 |
| PairSync Copy | 8,589,934,595 | 2.114 s | 4.06 |

The selection test called the transport directly with a sparse, mostly zero-filled fixture containing markers at the start, the 8 GiB boundary, and the end. SHA-256 matched on both Macs outside the timer. The Copy test used a dense file of repeated bytes plus a three-byte tail. Its timer ran through staging acknowledgment. Verification, publication, and Undo preparation brought the total to 4.125 s. Whisk carried the payload without fallback.

## Experimental compression and sparse writes

On December 17, 2026, two Apple silicon Macs connected by a 40 Gb/s Thunderbolt Bridge ran a disposable prototype based on `940547e`. The [140 trials](compression-trials.csv) passed independent SHA-256 comparisons over 463.75 GiB of logical data. The prototype used a private helper protocol. Production Whisk sends the uncompressed archive over TLS. OpenSSH compression only affects traffic carried by SSH.

The fastest single push reached **6.885 GB/s** with Zstd fast 5 on four files totaling 4 GiB. Each repeated a 1 MiB sample containing 128 KiB of random bytes and 896 KiB of zeros. The framed stream was 539,359,827 bytes. The fastest pull reached **5.496 GB/s** on a separate long-zero-run trial. These are effective file rates. Neither direction demonstrated a sustained 6 GB/s median. The local disk was about 98% full and other builds were running.

For confirmation, each data region contained fresh random bytes. Four files totaled 4 GiB per invocation. The table gives medians of three trials per direction, reversing the order of methods for the middle trial. SSH was already connected. Timing ran from CLI startup through publication, acknowledgment, and exit. Hashing and setup of the SSH master were outside the timer. There was no forced disk flush.

| Data then zeros | Method | Push GB/s | Pull GB/s |
| --- | --- | ---: | ---: |
| 1 MiB then 7 MiB | Uncompressed TLS with hole punching | 2.485 | 2.386 |
| 1 MiB then 7 MiB | LZ4 with hole punching | 4.802 | 4.630 |
| 1 MiB then 7 MiB | Zstd fast 5 with hole punching | 4.907 | 2.212 |
| 1 MiB then 7 MiB | Apple LZ4 with hole punching | 3.880 | 2.465 |
| 128 KiB then 896 KiB | Zstd fast 5 with ordinary writes | 4.457 | 0.716 |
| 128 KiB then 896 KiB | Zstd fast 5 with hole punching | 4.531 | 5.278 |

The APFS receiver tested trailing 64 KiB regions for zeros before deallocating those ranges in newly staged files. All [36 explicit hole-punching trials](compression-allocation.csv) used 512 MiB of allocated space per 4 GiB copy. Seeking over zeros alone did not reliably preserve holes after close. No tested codec saved meaningful space on incompressible blocks.

In the CSV, `extent` and `fresh` are the long and short runs above. The `vm`, `logs`, and `random` fixtures repeat a distinct 1 MiB sample per file. The 128 MiB trials are startup checks. Codec suffixes give encoder and decoder worker counts for ordered 1 MiB blocks. `holes` means seek only and `punch` means explicit hole punching. `lz4` and `fast` use LZ4 accelerations 1 and 8, `z1` and `z5` are Zstd levels -1 and -5, `apple` and `lzfse` use Apple Compression, and `pages` omits all-zero 16 KiB pages using a bit mask. `raw` is uncompressed TLS. `ssh` and `sshz` use one SSH channel without and with zlib. Framed bytes exclude TLS overhead. Outgoing bridge counters can double-count bytes.

## PairSync staging checks on macOS

On December 20, 2026, two Apple silicon Macs used a verified Thunderbolt link to pull 381,003,600,000 logical bytes in 3,400,581 files. PairSync 0.15.1 took 176.13 seconds through Whisk acknowledgment and 24.58 seconds to finish. The parallel development build took 189.43 and 5.47 seconds respectively. Most files were empty and the payload used clones of a 1 GB random file. These are single runs with different test launch contexts.

Checking the same destination separately with `--whisk-check-stage` took 23.98 seconds with the serial helper and 5.79 seconds with the parallel helper. The complete output receipts matched, including the Undo digest. On the first destination the prototype took 5.81 seconds and the serial helper took 24.37 seconds. See the [PairSync benchmark](https://github.com/shreeve/pairsync/blob/main/docs/whisk-benchmark.md#parallel-staging-check-on-a-381-gb-tree) for the fixture and timing boundaries.

### Indexed folder checks

December 20, 2026. On a synthetic 3,707,602-entry nested tree, the prior staging helper took 50.88 and 50.28 seconds to check metadata. The indexed helper took 10.85 and 10.73 seconds between those runs. The Undo digest, original tree digest, counts and byte totals matched. Peak resident memory increased from about 4.5 to 29 MiB. These isolated checker times exclude transfer and schedule generation. See the [PairSync measurements](https://github.com/shreeve/pairsync/blob/main/docs/whisk-benchmark.md#indexed-checks-on-nested-folders) for the layout and a separate end-to-end Thunderbolt test.
