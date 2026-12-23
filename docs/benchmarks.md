# Benchmarks

Whisk against `rsync -a` (3.5.2), both with the same files, in turns. Each time is the median of three runs and covers the whole command, including the login.

- **Small files:** 60,000 files, about 6 KB each, 0.37 GB in 1,224 folders.
- **Large files:** four files of 1 GB between the Macs, and of 0.5 GB on one Mac.
- **First** copies everything. **Again** repeats the sync with nothing changed.

## Between two Macs, with a Thunderbolt cable

Whisk was given the other Mac’s normal name and found the cable by itself. `rsync` was told to use the cable’s address, so both used the same route.

| | Whisk | rsync | |
| --- | ---: | ---: | ---: |
| Send small files | 3.33 s | 13.57 s | 4.1× |
| Send again | 0.42 s | 3.28 s | 7.9× |
| Fetch small files | 2.62 s | 13.49 s | 5.1× |
| Fetch again | 0.38 s | 0.65 s | 1.7× |
| Send large files | 2.82 s | 9.55 s | 3.4× |
| Send again | 0.28 s | 0.16 s | 0.6× |
| Fetch large files | 1.72 s | 14.59 s | 8.5× |
| Fetch again | 0.30 s | 0.15 s | 0.5× |

With only four unchanged files there is nothing to gain, and Whisk spends about 0.15 s more to find and check the cable.

## On one Mac, on the same disk

| | Whisk | rsync | |
| --- | ---: | ---: | ---: |
| Copy small files | 0.79 s | 24.97 s | 32× |
| Again | 0.27 s | 0.51 s | 1.9× |
| Copy large files | 0.05 s | 5.71 s | 119× |
| Again | 0.01 s | 0.05 s | 4.8× |

Here Whisk clones the files, which APFS does without copying any data. A copy to another disk has to move the data, and the gap is smaller.

## Conditions

Two Apple silicon Macs with macOS 27, December 22, 2026. Both were busy with other work, with a load of 15 to 40, so the times vary from run to run. After the local runs, the script compares Whisk’s copies with the originals, byte for byte. Between Macs it does the same for the files that came back.

```sh
scripts/bench.zsh                    # On this Mac
MB=4000 scripts/bench.zsh studio.local   # To and from another one
```

Measurements of earlier engines are in this file’s history.
