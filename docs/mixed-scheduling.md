# Remote DATA receiver: mixed files and worker reuse

**Decision:** keep mixed scheduling with four scoped workers. In 32
confirmation pairs it cut median paired receiver time by **48.86%**.
Small and large controls saved 1.57% and 0.13% respectively. Comparing
separate medians also passes: 47.96% less mixed time, 1.18% less small
time, and 1.68% more large time.

Keep persistent workers and cross-batch buffers in the harness only.
At fixed widths of four and eight, thread reuse alone increased mixed time
by 0.25% and 4.51%, and retaining buffers saved 0.98% and
9.41%. The combined eight-worker pool saved 20.04% in confirmation but
only 6.92% in the initial trial. Eight fresh workers saved 10.59% on
mixed files in one comparison and only 2.89% on small files. The mixed
baseline varied from 54 to 118 ms across comparisons. Keep the existing
worker and buffer budget until the width result repeats under steadier load.

## Experiment

Release library tests on macOS 27.2.1, arm64, APFS, Rust 1.100.0, Whisk
`870e77d` plus working changes. The [receiver harness](../src/sync/remote/source/scheduling.rs)
uses a preframed, memory-resident stream per batch and a fresh disposable
directory per trial. Run from the repository root:

```sh
ripsaw run -j pairsync:check --max-job 1 -t 15m -- cargo test --release --locked --lib paired_scheduling -- --ignored --nocapture --test-threads=1
```

Timing starts at scheduling and ends after all replies, private installs,
and worker joins. Verification is off. Outside the timer, the harness checks
stream exhaustion, entry count, every slot's bytes, mode, mtime, link count,
and reported destination stamp. A separate test enables verification and
checks continuation framing, retries, withdrawals, edits, and a following tag.
These are warm receiver measurements. They exclude source reads, SSH, TLS,
request encoding, journal work, publication, and the final receipt. There is
no second host. The figures cannot predict end-to-end or physical link rates.

| Shape | Batches of 128 | Files per batch | Total payload |
|---|---:|---|---:|
| Mixed | 12 | 124 × 1,024 bytes and 4 × 131,072 bytes, interleaved every 32 entries | 7.815168 MB |
| Small | 12 | 128 × 1,024 bytes | 1.572864 MB |
| Large | 2 | 128 × 131,072 bytes | 33.554432 MB |

Each pair shares identical input. Round zero warms both sides. Odd rounds
run the candidate first, even rounds the baseline first. The primary measure
is the median of `100 × (1 − candidate_ms / baseline_ms)` across measured
pairs. Positive values mean less time. The gate is ≥10% on the intended
workload and ≤5% regression on controls. The tables also give separate time
medians. No measured rounds are trimmed.

## What the policies change

- **Base** reproduces the all-small eligibility check. A single larger file
  makes the batch serial. All-small batches use four workers.
- **Mixed** requires at least 32 files of at most 65,536 bytes and only regular
  files. Four workers share the ordered reader. A worker holds the reader
  lock through a large file's streaming install. Already buffered small
  installs can finish. **Eight** uses the same rule with eight workers.
- **P*n*** keeps *n* workers across batches, with new small-file buffers
  each batch. **R*n*** also retains each worker's buffers. Counts include
  the caller. The test pool uses one bounded start and completion channel
  per helper, with a barrier between batches. The caller supplies all
  batches up front in the harness; real staging supplies at most 128 tasks
  per call. The pool never requests the next batch early.

The receiver consumes a response once and pairs it with its result slot
under the same lock. It retains one small payload per worker and serializes
large metadata or resource forks. Streaming uses the existing extent pump.
No additional wire records, reorder queue, or unchecked parent cache are
needed. The flat fixture uses numbered private slots. It cannot measure
ancestor traversal on a selected tree. Those checks validate live names,
and a `REDO` still requires decoding the replacement stamp.

## Initial trial

The two-pass eligibility check failed the large control (−5.19% paired)
despite a 44.33% mixed win. The largest persistent pool improved small
time by 8.18% paired; the ratio of separate medians gave 10.79%. Neither
worker reuse nor buffer retention qualified on paired results. Peak RSS
was not captured for this exploratory run.

| Shape | A | B | Pairs | A ms | B ms | Paired saving |
|---|---|---|---:|---:|---:|---:|
| mixed | Base | Mixed | 8 | 143.196 | 68.505 | +44.33% |
| mixed | Mixed | R1 | 8 | 60.861 | 99.751 | -64.17% |
| mixed | Mixed | R2 | 8 | 74.583 | 78.240 | -12.60% |
| mixed | Mixed | R4 | 8 | 70.373 | 75.586 | -5.13% |
| mixed | Mixed | R6 | 8 | 69.191 | 63.706 | +8.30% |
| mixed | Mixed | R8 | 8 | 64.648 | 59.919 | +6.92% |
| mixed | P4 | R4 | 8 | 67.733 | 65.008 | +0.08% |
| small | Base | Mixed | 8 | 69.631 | 65.174 | +3.39% |
| small | Mixed | R1 | 8 | 66.040 | 118.356 | -79.23% |
| small | Mixed | R2 | 8 | 54.886 | 72.891 | -28.72% |
| small | Mixed | R4 | 8 | 54.325 | 54.310 | +0.32% |
| small | Mixed | R6 | 8 | 57.866 | 52.140 | +8.93% |
| small | Mixed | R8 | 8 | 58.709 | 52.373 | +8.18% |
| small | P4 | R4 | 8 | 54.706 | 54.191 | -1.27% |
| large | Base | Mixed | 8 | 22.382 | 23.827 | -5.19% |

<details>
<summary>Initial trial times in ms (A/B, warm-up first)</summary>

```text
mixed Base Mixed
  110.322/70.911 111.594/80.518 110.770/63.179 99.337/56.241 170.527/72.102 219.499/79.077 211.960/177.340 167.793/63.503
  118.598/64.907
mixed Mixed R1
  73.408/105.771 62.692/100.668 61.324/99.172 127.990/97.216 56.875/98.866 57.941/104.181 60.397/99.953 62.297/101.443
  59.220/99.548
mixed Mixed R2
  59.142/79.729 59.127/71.489 124.152/70.116 69.082/72.082 70.381/74.888 68.345/81.593 130.246/88.548 78.785/99.950
  82.439/97.937
mixed Mixed R4
  100.092/73.457 68.852/66.936 65.213/74.780 70.887/70.230 77.328/84.731 90.004/123.325 76.959/77.653 67.040/66.610
  69.859/76.392
mixed Mixed R6
  64.585/59.872 80.845/62.819 67.430/61.878 64.380/58.998 75.168/69.041 63.119/65.678 67.511/65.805 71.191/64.594
  70.871/59.526
mixed Mixed R8
  64.097/68.107 65.261/61.226 63.970/60.338 68.922/59.501 64.035/60.413 67.262/58.898 63.942/59.043 71.115/59.100
  63.554/66.232
mixed P4 R4
  70.225/66.457 64.970/64.942 66.922/70.197 63.761/63.692 68.544/62.945 81.055/64.566 65.588/282.358 75.205/186.408
  80.091/65.074
small Base Mixed
  80.022/62.633 66.362/71.451 59.872/65.760 112.607/61.471 58.096/60.145 78.692/61.732 78.108/66.164 65.469/64.588
  72.900/68.944
small Mixed R1
  76.291/339.683 83.763/268.481 66.168/114.605 73.202/290.889 66.402/111.250 65.911/122.106 62.727/132.223 60.102/103.344
  60.096/102.088
small Mixed R2
  54.872/67.769 54.354/70.171 57.541/82.734 55.419/90.185 126.466/72.489 58.507/73.293 53.550/68.724 53.797/94.934
  52.545/67.196
small Mixed R4
  56.797/55.549 52.752/53.210 53.912/54.826 53.709/54.601 57.493/53.750 53.716/54.941 54.968/54.019 54.738/53.907
  60.371/55.218
small Mixed R6
  53.239/49.747 53.282/49.706 57.052/77.679 59.265/49.937 58.376/51.281 61.605/57.682 64.725/53.785 57.150/52.469
  57.356/51.811
small Mixed R8
  60.823/52.766 53.073/56.698 66.342/53.089 65.060/51.482 59.098/73.856 55.324/49.953 58.321/51.658 53.459/49.898
  69.118/64.928
small P4 R4
  56.559/65.126 59.275/51.450 55.937/63.556 53.648/53.087 52.531/56.381 51.424/52.954 59.720/60.984 54.904/55.140
  54.507/53.242
large Base Mixed
  22.541/23.788 20.089/22.588 20.555/21.494 28.788/25.149 23.518/24.633 21.246/25.301 26.249/21.268 20.565/23.021
  25.688/27.136
```

</details>

## Confirmation

The second trial counts eligible files and rejects other kinds in a single
pass. It uses 32 pairs for each scheduling comparison, eight for each pool
width, and 16 to separate worker count, thread lifetime, and buffer lifetime
at four and eight workers. The large control stays serial under both
scheduling rules. The two runs occurred on a shared machine; variation in
the control cannot be attributed to a particular cause.

The confirmation test process peaked at **69.321 MB RSS** (69,320,704
bytes, `/usr/bin/time -l` on the release test binary), including input
frames and validation. The high-water mark covers all policies together.
Only one destination existed at a time; the largest held 33.554432 MB of file data.

| Shape | A | B | Pairs | A ms | B ms | Paired saving |
|---|---|---|---:|---:|---:|---:|
| mixed | Base | Mixed | 32 | 104.438 | 54.352 | +48.86% |
| mixed | Mixed | R1 | 8 | 63.823 | 100.020 | -61.68% |
| mixed | Mixed | R2 | 8 | 69.542 | 108.117 | -51.14% |
| mixed | Mixed | R4 | 8 | 117.800 | 116.707 | -1.60% |
| mixed | Mixed | R6 | 8 | 100.317 | 93.293 | +7.17% |
| mixed | Mixed | R8 | 8 | 80.425 | 62.318 | +20.04% |
| mixed | Mixed | Eight | 16 | 87.536 | 64.216 | +10.59% |
| mixed | Mixed | P4 | 16 | 63.273 | 63.454 | -0.25% |
| mixed | P4 | R4 | 16 | 66.044 | 60.421 | +0.98% |
| mixed | Eight | P8 | 16 | 59.719 | 59.510 | -4.51% |
| mixed | P8 | R8 | 16 | 67.182 | 62.829 | +9.41% |
| small | Base | Mixed | 32 | 53.665 | 53.031 | +1.57% |
| small | Mixed | R1 | 8 | 52.743 | 97.014 | -82.98% |
| small | Mixed | R2 | 8 | 52.444 | 66.439 | -26.95% |
| small | Mixed | R4 | 8 | 52.503 | 59.401 | -12.38% |
| small | Mixed | R6 | 8 | 54.820 | 49.809 | +8.06% |
| small | Mixed | R8 | 8 | 52.695 | 50.367 | +5.93% |
| small | Mixed | Eight | 16 | 53.579 | 52.852 | +2.89% |
| small | Mixed | P4 | 16 | 51.959 | 51.434 | +1.06% |
| small | P4 | R4 | 16 | 52.328 | 51.880 | +0.55% |
| small | Eight | P8 | 16 | 51.320 | 50.141 | +0.94% |
| small | P8 | R8 | 16 | 49.933 | 50.049 | +0.08% |
| large | Base | Mixed | 32 | 20.270 | 20.611 | +0.13% |

<details>
<summary>Confirmation times in ms (A/B, warm-up first)</summary>

```text
mixed Base Mixed
  104.552/102.811 122.648/57.847 578.932/200.883 126.151/63.323 99.963/70.145 92.851/55.796 127.628/50.032 100.478/55.885
  115.678/49.938 123.437/53.351 105.974/53.949 164.836/70.792 95.516/49.071 102.901/56.268 96.188/51.903 91.125/63.437
  95.545/149.996 501.192/146.358 569.720/51.164 175.296/48.927 87.284/51.682 108.651/54.755 88.099/47.590 90.941/48.909
  92.159/51.144 91.896/52.522 96.094/63.907 151.120/75.957 146.912/49.209 97.217/48.502 114.764/50.722 102.846/56.808
  118.286/62.706
mixed Mixed R1
  62.130/97.764 54.834/95.372 81.071/102.947 66.368/107.533 55.487/91.410 267.248/98.863 134.001/101.178 55.873/183.484
  61.278/98.860
mixed Mixed R2
  59.684/83.740 63.283/91.306 70.283/108.277 70.207/104.334 68.878/114.725 65.096/107.956 78.607/108.886 74.966/115.196
  68.635/100.036
mixed Mixed R4
  247.232/220.548 115.413/193.291 137.965/121.698 128.246/83.214 219.417/98.330 112.255/131.686 120.188/111.715 78.237/380.507
  98.646/108.760
mixed Mixed R6
  103.709/101.912 106.922/99.538 134.726/97.585 430.218/102.777 68.606/100.681 71.036/88.952 93.712/89.002 316.293/79.339
  60.706/56.188
mixed Mixed R8
  77.852/56.020 60.549/61.679 66.914/456.446 79.654/62.956 85.325/69.009 73.689/67.280 341.564/59.864 81.197/55.862
  88.457/59.633
mixed Mixed Eight
  65.146/59.608 57.770/327.531 63.341/57.677 57.616/64.631 289.908/56.160 412.494/378.174 144.744/50.100 118.747/51.042
  157.133/109.065 103.863/91.157 71.210/60.269 65.134/60.288 151.712/73.159 63.276/63.802 62.358/73.215 140.382/56.714
  63.681/74.967
mixed Mixed P4
  62.078/60.008 55.951/63.735 54.348/136.288 65.307/57.613 63.795/134.727 57.989/56.394 77.356/61.376 67.084/60.547
  62.752/138.428 85.365/65.317 70.814/86.840 59.069/60.352 61.509/149.164 70.631/65.385 83.155/63.174 56.078/56.145
  58.560/58.778
mixed P4 R4
  56.476/59.176 147.202/59.425 63.016/61.301 62.891/82.341 71.318/68.948 75.863/84.270 66.849/69.384 65.311/56.723
  68.367/67.746 55.371/54.794 55.683/59.033 65.497/57.598 62.444/59.540 67.514/83.308 59.101/58.924 79.029/56.230
  66.591/68.841
mixed Eight P8
  55.240/63.896 60.526/56.159 57.839/59.457 64.839/58.720 64.822/124.246 99.666/126.180 58.602/77.935 56.561/86.160
  58.911/55.062 55.588/57.606 54.556/57.495 57.728/57.841 98.981/58.603 63.311/69.342 56.447/60.010 63.894/59.563
  69.801/74.949
mixed P8 R8
  68.066/56.480 69.314/63.887 68.307/98.770 57.514/57.256 62.055/62.718 72.601/64.353 68.158/121.432 76.433/68.035
  73.562/60.422 59.955/59.239 65.823/57.676 65.071/55.939 92.236/74.873 66.206/54.677 63.991/122.680 61.927/62.940
  69.834/59.512
small Base Mixed
  59.263/58.171 147.479/66.965 59.585/68.298 73.902/62.202 66.703/64.716 127.203/61.744 64.146/54.989 53.891/57.712
  68.384/52.669 54.069/53.252 53.780/54.304 53.549/54.681 54.945/52.494 54.451/52.809 69.410/66.439 52.149/51.885
  54.458/51.653 52.087/55.101 58.686/58.204 53.543/50.971 52.767/52.420 52.868/52.008 52.567/51.303 51.118/51.507
  51.474/50.955 59.069/75.197 51.867/55.166 50.716/51.717 52.177/50.890 52.311/51.351 53.260/49.879 51.024/52.748
  51.448/89.289
small Mixed R1
  57.095/94.877 51.827/94.297 54.207/94.505 53.273/97.144 52.978/99.368 51.252/96.885 54.673/97.353 52.095/118.785
  52.509/96.411
small Mixed R2
  54.198/65.974 110.061/65.996 51.663/70.614 52.047/66.883 52.129/65.470 87.600/64.746 52.208/70.416 55.977/65.088
  52.679/67.593
small Mixed R4
  53.447/58.004 52.072/56.147 52.113/75.966 51.766/52.482 51.284/56.055 111.792/151.713 130.149/150.264 53.694/62.655
  52.893/55.519
small Mixed R6
  53.708/53.095 53.112/52.964 91.191/49.433 56.725/49.007 51.591/50.177 50.674/65.063 51.937/49.442 61.744/54.760
  56.528/49.143
small Mixed R8
  52.275/50.795 79.049/49.347 57.454/50.400 51.382/50.444 52.333/50.335 52.081/124.586 52.126/49.408 53.058/49.368
  57.266/53.457
small Mixed Eight
  52.546/50.196 52.470/53.933 119.945/57.445 52.333/50.763 54.228/51.634 54.101/53.483 53.057/114.044 50.432/77.088
  52.715/49.675 51.611/50.102 54.923/53.350 109.951/51.062 57.427/49.486 55.462/50.518 50.783/54.673 51.250/52.353
  54.502/54.034
small Mixed P4
  54.118/53.116 55.085/52.591 50.445/51.027 50.780/53.685 52.270/72.894 51.525/53.257 52.001/51.551 53.141/50.357
  51.881/53.269 55.819/51.148 118.856/51.316 53.789/52.052 50.740/50.104 51.048/51.282 51.918/49.319 118.540/49.766
  51.353/56.611
small P4 R4
  52.145/54.654 72.556/51.301 51.123/55.325 51.941/50.734 51.783/56.518 50.215/51.283 50.967/52.387 53.107/108.683
  51.631/52.024 50.360/51.637 54.234/50.856 52.715/51.735 118.136/54.815 50.729/52.425 69.755/51.645 53.511/52.300
  53.476/51.540
small Eight P8
  50.509/49.269 52.707/52.946 50.545/49.999 116.857/48.937 51.963/52.808 49.495/50.802 49.782/49.398 48.892/50.334
  50.215/49.818 51.490/49.863 49.259/54.357 49.977/49.422 51.266/115.007 62.728/48.884 52.777/50.564 51.921/50.283
  51.374/49.376
small P8 R8
  122.527/52.584 51.194/48.739 48.431/50.366 51.309/50.676 50.180/49.935 49.134/53.112 49.854/50.162 48.343/50.420
  116.995/50.648 50.012/52.340 50.044/48.956 49.518/51.012 49.277/49.008 122.343/49.765 50.903/49.329 49.217/49.377
  48.978/49.325
large Base Mixed
  86.673/55.233 59.293/56.231 47.787/47.696 38.986/42.123 40.969/41.953 42.265/35.792 52.685/39.975 36.947/34.716
  20.560/22.320 19.904/20.205 21.063/20.148 19.912/20.366 21.931/20.605 20.018/20.808 19.348/21.081 20.071/19.998
  19.414/19.774 20.192/19.400 19.897/21.875 20.583/22.760 21.107/19.717 20.175/20.162 19.778/19.496 20.278/19.763
  19.979/19.900 21.145/19.865 20.237/20.130 22.530/21.654 20.391/21.446 19.778/23.620 19.909/20.076 19.539/20.499
  20.262/20.617
```

</details>
