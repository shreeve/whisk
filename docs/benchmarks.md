# Benchmarks

These macOS measurements come from one workload on December 16, 2026. GB and MB use powers of 1,000. GiB and MiB use powers of 1,024. The source tree and machine-specific settings are private. The commands below run the same stages on your own data.

## Run a comparison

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
