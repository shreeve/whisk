# Whisk and PairSync action plan

Scope: the reviewed Rust engine, its private peer, and the native PairSync client.
Starting points: Whisk `870e77d` and PairSync `2803d8a`. See [engine contracts](docs/engine.md),
[measurements](docs/benchmarks.md), and [verification](docs/verification.md).
Check a box only after the implementation and the relevant checks pass. A prototype,
a synthetic result, and a hardware result are separate evidence.

## Operating rules

Rust owns discovery, comparison, authorization, execution, and recovery. Swift presents
the review, collects explicit consent, and displays the receiver's result. Preserve
whole-file transfer, independent optional rereads, literal links, selected hard-link
topology, checked metadata, exclusive publication, and live-source withdrawals.
Keep Undo and routine retention of replaced or deleted objects out of scope.
Never automatically dispose of uncertain data. Never infer deletion consent from a
cache, a disappeared source, or a filtered view. Require a verified receipt for success.

For each optimization, alternate baseline and candidate order on identical disposable
inputs. Record individual results, medians, source revision, route, verification setting,
cache conditions, and both hosts' peak memory. Require at least 10% median improvement
on the intended workload, at most 5% regression on controls, bounded resources,
identical decisions, independent receiver validation, and passing cancellation and
recovery tests. Keep rejected measurements. Require focused independent review of
changes to authority, private storage, or publication before release.
The owner accepted a smaller gain for the private directory manifest and
producer queue trials. Retain the control, safety, and verification criteria.

## Work and acceptance criteria

- [x] **0. Starting safeguards.** Selected-root publication with internal hard links,
  cross-batch cancellation cleanup, cancellable SSH and TLS, confirmed unpublished
  failures, literal folder links, progress and rates, warnings, helper caching, and
  debounced review search. The linked-folder fixture improved 58.2%.
- [x] **1. Recovery.** Show the destination, job, affected names, expected and observed
  evidence, and retained space. Distinguish clean failure, unknown outcome, completed,
  accounted interruption, and uncertain interruption. Reinspect under lock on explicit
  archive and release. Preserve private data and block unresolved permission repairs.
  Only dispose of proven eligible records with explicit consent. Exercise stale
  inspections, interrupted renames, metadata, links, verification, lost replies,
  and receipt failures locally and on the remote receiver.
- [ ] **2. Measurement.** Split discovery, comparison, approval, preflight, journal
  setup, installation, metadata, sealing, final validation, publication, reconciliation,
  acknowledgment, and usable refresh. Count remote operations, workers, data, and
  metadata costs. Separate review time from machine time. Explain the historical
  14.54 s preparation and 150.4 s staging windows on a matched rerun.
- [ ] **3. Small and mixed files.** Compare 1, 2, 4, 6, and 8 persistent workers,
  reusable buffers, mixed-size batches, and bounded overlap of requests and writes.
  Preserve wire order, cancellation, hydration restrictions, and exact cleanup on error.
  Investigate repeated decoding and parent checks. Gate each change independently.
- [x] **4. Publication and incremental work.** Test independently sealed new subtrees
  alongside existing targets. Exclude cross-boundary links, unsealed ancestors, and
  overlapping deletion scopes. Check interruption at every rename. Batch eligible
  Mirror absence checks and overlap remote listings. Keep live checks immediately
  before displacement. Compare multi-root, incremental, and deletion workloads.
- [ ] **5. APFS and repeated comparisons.** Isolate provenance, quarantine, ordinary
  attributes, resource forks, ACLs, and combinations against a plain control. Compare
  clone eligibility, compressed files, and installation separately. Validate any
  metadata cache against fresh walks after random data and metadata edits, renames,
  deletions, inode reuse, dropped events, and remounts. Require device-relative
  continuity and fresh fallback on ambiguity before pruning a walk.
- [x] **6. Conflicts.** Explicitly review and approve a reduced scope. Protect every
  affected subtree and alias group, report omissions, recompute deletion authority,
  and retain hard stops for identity changes, overlap, and ambiguous mutations.
  Verify Mirror never removes a protected descendant.
- [ ] **7. Durability.** Keep stronger completion off by default. Establish filesystem
  guarantees for data, namespace, and ordered journal persistence, test barrier errors
  and interrupted completion, and measure overhead before promising power-loss
  protection. A volume flush alone is insufficient evidence.
- [ ] **8. Native responsiveness.** Record both revisions and check the C interface
  against the linked library. Measure localized review filtering, wide directory
  browsing, first progress, and refreshed listing availability separately from visible
  frame timing. Keep selection, keyboard focus, and consent stable during updates.
- [ ] **9. Regression matrix.** Run the workloads below on local folders, separate
  APFS storage, SSH, and Thunderbolt, in both directions where applicable. Inspect
  receipts and independently compare bytes, metadata, sparse extents, and links.
  Measure verification separately. Use Ripsaw on each participating host. An APFS
  image exercises volume behavior; physical results require a dedicated expendable drive.
- [x] **10. Stream a selected new folder.** Approve only a single absent writable
  root for explicit Copy, persist its job location, and overlap checked discovery
  with private staging. Require exact one-use remote offers and bounded pages.
  Show live bytes while the count grows. Validate every sealed descendant and
  publish the root exclusively. Exercise disappearance, edits, cancellation,
  full storage, tampering, and both remote directions.

## Evidence and remaining work

### Readiness by target

| Target | Measured result | Remaining check |
|---|---|---|
| Dense Copy at 4 GB/s | [Warm 400 GB pushes](docs/benchmarks.md#sustained-400-gb-transfer-profile): 4.400 GB/s with the signed helper and 4.333 GB/s with instrumentation. | Confirm on unique cold data and in reverse with enough free storage. |
| Start a new folder within 2 s | On one million files, 0.319 s to approval and 0.352 s to first send. With 70,528 synthetic entries, the first send took 0.213 s at the median. | Measure the foreground app with a representative selection. |
| Mixed Copy at 2.5 GB/s | Signed helper `327a973d…`: 1.009 GB/s push and 1.093 GB/s pull. | Both directions miss the target. |
| One million files in 30 s | Cloned payloads: 236.108 s through receipt. [Unique six-byte payloads](docs/benchmarks.md#one-million-unique-six-byte-files) under shared load: 544.448 s, including 425.267 s installing files. | Compare against [native creation](docs/benchmarks.md#one-million-files-apfs-and-transport-references) on matching trees. Measure overhead per file, repeated lookups, and waits separately. |
| Fresh repeat in 10 s | 5.340 s on local APFS on the second Mac. Physical bridge: 32.367 and 33.061 s with cloned payloads; 50.177 and 54.299 s with unique payloads under load. | Physical repeat remains over budget. Require continuity proof before using an index. |
| Cancel within 250 ms | Loopback cleanup observed within 88 ms on both Macs after 2,048 files. Second Mac local median: 895 ms after 32,768 files. | Large-tree cleanup exceeds the target. |
| First progress within 125 ms; filtering within 100 ms | Workspace progress in 11–16 ms. Nine foreground searches took 91 ms at the median, 95 ms at worst, including the typing delay. | Measure first activity separately from the streaming label and sheet dismissal. |
| Local, separate volume, SSH, and Thunderbolt | Directory round trips passed on local folders, a disposable APFS image, SSH, and verified Thunderbolt. | Run on a designated physical external APFS drive. |

### Qualification notes

- **Development bundle:** [local comparison and packaging checks](docs/benchmarks.md#local-apfs-probe-scheduling)
  cover parallel APFS probes, serial large reads, deferred pairs, and joining
  every comparison worker on failure. Both controllers passed 11 physical
  tests with `327a973d…`. One second-Mac library failure lost its diagnostic;
  five repetitions passed on each Mac. Retain complete failures on future runs.
- **Recovery and conflicts:** local and loopback tests cover linked exchanges
  before and after each record, stale evidence, interrupted cleanup, deliberate
  archive, receipt disposal, skipped history, and protected Mirror descendants.
  Unknown outcomes retain the receiver locator. Before release, independently
  review the final authority, private storage, and publication changes.
- **Measurement:** the [physical million-file run](docs/benchmarks.md#physical-thunderbolt-one-million-small-files)
  separated 32.731 s preflight, 166.085 s installation, and 36.394 s validation.
  The profiled build and host load differ from the historical baseline.
  A matched attribution of the historical intervals remains open.
- **Scheduling and publication:** [worker trials](docs/mixed-scheduling.md)
  support four scoped workers. [Page reads](docs/benchmarks.md#reading-stored-review-pages)
  cost under 1% at the median. Investigate installation and ordered reader
  waits. The combined directory close and listing trial and the live Mirror
  overlap trial failed control gates. Keep separate requests. An unchanged
  regular file beside a new folder saved 59–61% in paired local trials. Tests
  cover mutations, occupied directories, the 128-root limit, and interruption
  between renames.
- **Packed manifests:** [private tree trials](docs/benchmarks.md#private-directory-manifest-trials)
  removed 40,000 individual lookups on 20,000 files. Validation and publication
  improved, with a paired receipt gain of 5.27% in the prototype and 13.35%
  in the first six production pairs on the grouped fixture. In the next six
  pairs, validation saved 45.58% but receipt regressed 12.01%. Repeat under
  controlled load before claiming an overall speedup. Streaming APFS Copy uses
  [64-byte records, literal names, and a presence bitset](src/sync/scan/manifest.rs)
  independently before sealing and after activation. The 6.17% combined
  gain included the manifest. Adding queues to the manifest alone slowed
  receipt by 9.12% on 20,000 files and by 6.86–10.26% on controls.
- **Storage:** the second Mac furnished an untagged APFS control. The hosts
  differ. Keep fresh walks, ordinary completion, and conservative clone checks.
  Random-edit comparisons and seven injected barrier failures passed. Event
  continuity and power-loss guarantees remain open.
- **Native checks and matrix:** the foreground suite passed normal, large,
  and streaming cases with disposable app identities. Nine searches took
  91 ms at the median and 95 ms at worst. Streaming was observable through
  Accessibility 391 ms after confirmation. Time to the first visible progress
  frame remains open. A disposable APFS image covers separate-volume behavior.
  A dedicated external drive and
  sufficient space for cold 400 GB transfers in both directions remain required.

### Streaming Copy checks, December 21, 2026

PairSync 0.16.0-dev (25d1), Whisk 0.4.0, `pairsync/0.4.0/engine-13`.
Both starting revisions have working changes. The release tests use disposable
folders and recovery directories. See [measurements](docs/benchmarks.md#streaming-capacity-trials).

| Check | Result |
|---|---|
| [Directory readers and workers](docs/benchmarks.md#directory-reader-and-worker-qualification) | Injected directory reader failures returned a review error and preserved a simultaneous permission error. Signed `e766333d…` matched both Macs. All 11 physical tests passed on each controller. Swift release: 203 passed and 13 environment skips. |
| [Receiver work above creation](docs/benchmarks.md#receiver-work-above-file-creation) | All 150 isolated runs passed independent checks. A minimal writer saved 10.51–16.50% on the original Mac. Consecutive folder assignment slowed the grouped workload. Retain the ordered reader. |
| [Source work](docs/benchmarks.md#source-work-above-opening-and-reading-files) | Across two sets of 150 isolated trials, the live root check cost 7.13–7.25 microseconds per file and the remaining request processing cost 0.24–0.30. The `getattrlist` alternative lost all 30 pairs. Retain the checked open. |
| [Mixed reader](docs/benchmarks.md#releasing-the-mixed-file-reader-after-the-last-frame) | 48 independently checked loopback Copies. Releasing the lock before metadata application and close saved 2.05% on mixed pull and regressed 0.13% on push. Retain the existing lock. |
| [Reviewed folder Copy](docs/benchmarks.md#private-manifests-for-reviewed-folder-copy) | All 36 physical checks passed. Grouped receiver lookups fell by 40,000 and paired receipts improved 20.48%. The wide control improved 23.23% without reducing lookups. A repeat on a loaded peer saved 18.95%, but its unchanged controls regressed 17.28% and 52.73%. Not adopted. Repeat on idle Macs. |
| [Grouped source checks](docs/benchmarks.md#grouped-source-checks) | 96 checked loopback transfers. Validation saved 40.78–43.82% on a grouped pull. Grouping final checks slowed reconciliation. Validation alone saved 3.52% through receipt on push and regressed 0.66% on pull. Keep these trials separate from production. |
| [8,192-file manifest](docs/benchmarks.md#manifest-capacity-on-the-physical-bridge) | 36 verified Thunderbolt Copies. The wide case saved 16,384 lookups and 10.96% through receipt. The nested control regressed 33.75%. Keep 4,096 until the controls pass. |
| [Published siblings](docs/benchmarks.md#checking-published-siblings-together) | All 48 copies passed. The grouped pull eliminated 8,000 name lookups but saved only 0.14% during reconciliation and regressed 1.80% through receipt. Keep individual live checks. |
| Parallel error handling | Fault injection in staging and postpublication verification reproduced two scope panics. Joining every started worker preserved the original errors in both cases. The staged trial left all 128 source files and no public entries. |
| Interrupted scan display | The sheet and log report confirmed publication amounts without a source denominator when the incomplete job has uncertainty and zero planned bytes. The release suite passed 203 enabled Swift tests, with 13 environment skips. All 11 physical tests passed on the first controller. Reverse Rust checks passed; the reverse Swift suite timed out during fixture creation. |
| Recovery and listing fixes | Signed `e87c0d09…` matched the development bundle and both installed helpers. All 91 source files in the qualification snapshot stayed identical. Rust, both Linux cross-checks, packaging, disposable APFS, and SSH passed. Swift: 202 passed, 13 skipped. Both controllers passed all 11 physical tests. See [the timing breakdown](docs/benchmarks.md#recovery-and-listing-checks). |
| Interrupted journal | Forced exit at a 24-byte writer boundary left 37 bytes of JSON and blocked inspection. With complete-line buffering the same exit left a 55-byte checked line, allowed inspection and explicit archival, and rejected truncation and a changed byte. |
| Interrupted discovery | Exit during staging left 524,288 private bytes. Detailed inspection counted all 524,288 bytes. It kept the folder uncertain and refused acknowledgment, archival, and disposal. |
| Inspection lifetime | Cancellation with 257 skips released spilled evidence immediately or on return from the active call. The last skipped path remained readable. |
| Unstable listing | A forced change during enumeration reproduced the unqualified error. A single change passed a fresh checked enumeration. Repeated changes reported the relative folder and left the public root absent. Privileged files still block publication. |
| Manifest and cancellation checks | `9f0e2522…` matched the development bundle and both installed helpers. Both controllers passed 11 physical tests, with independent checks on 129 files per direction. The 20,000-file receipt took 2.969 s, followed by a 1.023 s independent check. |
| Whisk | Formatting, strict Clippy in both feature configurations, rustdoc, Rust tests, both Linux cross-checks, CLI, examples, JSON, SSH, TLS, and reviewed push and pull passed. Seven standalone Mac tests passed; its opt-in peer test was skipped. |
| PairSync release, private loopback SSH | 215 tests, including 13 environment skips, zero failures with warnings as errors. After 2,048 private files, push and pull cleanup was observed within 86 ms. |
| Second Mac, per-removal checks | An isolated build using the cached Sparkle framework passed reviewed SSH in both directions, CLI SSH, JSON, and the Swift release suite (202 passed, 13 skipped). Two APFS image tests and the separate SSH exhaustion test passed. Loopback cleanup after 2,048 private files was observed by 134 ms on push and 117 ms on pull. |
| Native streaming sample | With per-removal checks, first progress 12.55 ms, copied bytes observed 215.02 ms, receipt 388.61 ms, and usable listing 432.35 ms. These are workspace events. Visible frame timing remains open; the console locked during the foreground tests. |
| Native Copy result | The 920 × 520 point offscreen check showed the streaming rate and count, final totals, **Copy completed**, and **8,257 items copied**. All 8,192 files and the unrelated sibling passed independent checks. |
| Cancellation | Five early disconnects per SSH direction: native task returned within 11.02 ms and private cleanup observed within 22.47 ms. Late local cancellation: 36 paired trials, 72 independently checked jobs. Four workers saved 23–33% on large workloads, with medians of 60, 247, and 988 ms after 2,048, 8,192, and 32,768 flat files. Large-tree cleanup exceeds the target. |
| Release cleanup recheck | Nine checks passed with 76, 387, and 1,247 ms medians on the shared Mac. Nested cancellation left no residue. Substituted files and unexpected hard links survived with the intent and blocked a clean-stop claim. |
| Per-removal checks | The second Mac passed 245 Rust tests and strict profiling Clippy. The checks cover moves during cleanup, interruption between log removals, worker initialization failure, interrupted metadata, and cancellation with installed aliases. Nine local release cancellations took median 68, 280, and 1,157 ms. A separate 72-job `fstatat` experiment regressed 7.17% at 2,048 files. Keep reopening the root. |
| Shared Mac with per-removal checks | The same nine local cancellation checks passed at medians of 72, 388, and 1,344 ms. The slowest cleanup took 2,503 ms at 32,768 private files. |
| Cleanup threshold | All 308 cancellations across two Macs passed. Start four workers at 256 regular-file records. Paired median savings were 27.92–54.21% on affected sizes, with at most 2.54% paired regression on controls. Eight workers missed the gate in the separate 234-job width trials. |
| Release cleanup at 256 | All 42 checks passed. Median time after 2,048 / 8,192 / 32,768 files: 79 / 278 / 1,000 ms on the original Mac and 41 / 141 / 511 ms on the second Mac. Large jobs remain above 250 ms. |
| Both controllers with `5c7ac8b6…` | 11 physical tests passed on the original controller. A separate Rust test launched from the second Mac's SSH shell passed a 40-file Thunderbolt push, pull, independent inventories, byte checks, and four clean reviews. |
| [Source metadata cache](docs/benchmarks.md#reusing-negative-source-metadata-evidence) | Rejected after 36 checked reviews. Eliminating 8,000 metadata reads saved only 7.86% through review. |
| [Comparison buffer](docs/benchmarks.md#allocating-comparison-buffers-on-demand) | Rejected after 48 checked reviews. Best paired saving 1.83%, with no resident memory reduction. |
| [Remote comparison probes](docs/benchmarks.md#scheduling-remote-probes-by-read-length) | 64 loopback SSH and 128 physical Thunderbolt Update reviews. Scheduling by read length saved 18.76–34.41% on physical head and tail mismatches. The worst control regression was 1.17%. Both hosts stayed below 13 MB. |
| Mixed Update and Copy | 64 additional physical reviews, two injected cancellations, and fresh reviews passed. Mixed review savings: 15.77% pull and 3.85% push. Six 4 GB streaming copies with `7f1f07be…` passed independent verification. Medians: 0.846 GB/s push and 0.821 GB/s pull. |
| Mixed Copy with `327a973d…` | Three connected 4 GB round trips passed independent inventory and SHA-256, plus 12 comparisons. Median throughput: 1.009 GB/s push and 1.093 GB/s pull. |
| [Dense transfer queue timing](docs/benchmarks.md#dense-transfer-queue-timing) | Twelve verified 4 GB transfers with two file sizes. Sender waits for file data stayed within 5.36 ms. Push medians 3.101/3.161 GB/s, pull 2.681/2.863 GB/s. These short transfers cannot establish the 400 GB rate. |
| Vectored TLS continuation writes | Rejected after 40 verified 2 GB transfers. Best median paired saving was 2.60%. Push time for ten 200 MB files regressed 9.56%. |
| Dense thread CPU profile | Twelve verified 2 GB transfers. Sender median rates inside extent transfers were 4.553–4.628 GB/s. Including setup, receipt, and exit, the medians were 2.608–3.113 GB/s. Keep one encrypted connection. |
| [Instrumented 400 GB push](docs/benchmarks.md#sustained-400-gb-transfer-profile) | Warm source, 92.310 s through receipt and exit (4.333 GB/s). Independent inventory, modes, timestamps, and SHA-256 passed in 162.816 s. The receiver waited 0.196 s for queue space. The slowdown at 160–220 GB coincided with higher sender CPU time. |
| Warm 400 GB with `327a973d…` | Connected streaming push: approval 0.190 s, receipt 90.711 s, and launch through exit 90.914 s (4.400 GB/s). Independent inventory, mode, modification time, and SHA-256 checks passed in another 182.993 s. The bundled helper and both installations matched before and after. |
| Grouping by comparison rounds | Rejected after 96 checked physical reviews. Fewer requests saved only 8.75% on mixed pull and 8.60% on mixed push. |
| Warm 400 GB with `7f1f07be…` | Streaming push of 2,000 distinct 200 MB files with shared source blocks: 139.642 s through receipt and exit (2.864 GB/s). Independent inventory and SHA-256 passed in another 165.615 s. |
| 400 GB reference workload with `7f1f07be…` | Ordinary reviewed push of 200 files of 2 GB each, backed by four APFS seeds: 203.628 s (1.964 GB/s), plus 164.896 s for independent inventory and SHA-256. The historical peak did not repeat. |
| Range scheduling with `7f1f07be…` | Both Macs passed 202 Swift release tests with 13 skips, APFS image checks, SSH exhaustion, and 11 physical tests per controller. Rust, both Clippy configurations, rustdoc, Linux cross-checks, CLI, examples, and standalone Mac checks passed. The 20,000-file receipt took 1.876 s. The second Mac passed 21 local cleanup checks; its median at 32,768 files was 454 ms. |
| [Local comparison probes](docs/benchmarks.md#local-apfs-probe-scheduling) | Rejected a per-window lock for large reads after 164 checked reviews. Head and tail mismatches improved 41.04–53.83%, but equal large files regressed 8.28% on the original Mac and 44.17% on the second. |
| Deferring unopened local files | Across 364 checked APFS reviews, deferring unopened large pairs during a full read saved 30.74–55.12% on head and tail mismatches and 33.56% on Quick Mode edits. Worst control regression: 2.81%. Forced contention, a poisoned lock, cancellation, and a mid-review edit passed in an isolated build. |
| [Streaming directory batches](docs/benchmarks.md#streaming-directory-batches) | Rejected unconditional batching by depth after 120 checks. A 1,024-parent Thunderbolt push saved 25.71%, but nested receipt time regressed 27.30%. A 32-directory minimum passed 96 checks and saved only 2.83% on the intended physical fixture. |
| [Physical receiver profile](docs/benchmarks.md#time-spent-receiving-small-files) | Twelve verified Thunderbolt copies and 16 with a breakdown of private installation. Exclusive creation was the largest median installation component. Checked close times varied widely. Preserve close errors and final identity checks. |
| Checked closes | Twenty additional verified copies timed `close` directly. Four workers stalled together for 522 ms during one nested copy. A single worker also stalled and increased paired median receipt time 11.24% on nested files and 73.08% on wide directories. |
| Physical checks with per-removal checks | Signed helper `b0367282…`, all 11 tests passed with the original controller. For 20,000 files: review 0.192 s, receipt 2.867 s, inspection 3.152 s, and independent check 0.432 s. With the other Mac controlling an isolated build, seven tests failed at Thunderbolt setup. A standalone socket reproduced the same route error under that Mac’s scheduler. |
| Capacity with `b0367282…` | Six 4 GB mixed jobs passed inventory and SHA-256 at median 0.694 GB/s up and 0.841 GB/s down. Twelve repeat comparisons were clean. Warm 400 GB push: 209.585 s (1.909 GB/s), plus 180.329 s for independent verification. |
| Development bundle with parallel cleanup | Helper `4a5337a1…` matched on both Macs. Signature, header, protocol, all 11 physical tests, and the 20,000-file sample passed. Receipt 2.116 s, inspection 2.269 s, and separate verification 0.357 s. Six unique 4 GB mixed jobs passed inventory and SHA-256 checks at median 0.936 GB/s up and 0.894 GB/s down. Loopback cleanup after 2,048 files took at most 85 ms. These measurements precede the per-removal container checks. |
| Connected comparisons | [Post-review trials](docs/benchmarks.md#streaming-after-the-safety-review): all 120 local and loopback copies and 24 physical copies passed independent checks. Nested Thunderbolt paired savings were 87.47% to first send and 33.52% through receipt. Flat receipt savings were 4.80%. |
| [70,528 synthetic entries](docs/benchmarks.md#streaming-70528-entries) | All four Thunderbolt copies passed independent checks. Median first send 3.481 → 0.213 s. Receipt 11.092 → 8.793 s. Both paths read zero content bytes for comparison. The source was disposable. |
| Copy review requests | The planner issued zero digest requests, but the source accepted an unexpected comparison request. `copy_review_is_inventory_only` reproduced the gap and passed after restricting comparison requests to Update and Mirror. |
| Copy execution requests | A fixture reproduced six invalid combinations of mode, verification setting, and request. `copy_rejects_in_place_metadata_requests` checks all 18 combinations. Keep Copy metadata and optional verification attached to `DATA`. |
| Execution checks with `26234609…` | Strict signature, both helper installations, and the engine-13 header matched. Both Macs passed the release loopback and APFS image suites and 11 physical tests per controller. The 20,000-file receipt took 2.177 s. |
| Engine-13 inventory checks | Helper `5cf8e143…`: Rust tests, both Clippy configurations, rustdoc, both Linux cross-checks, CLI, examples, JSON, SSH, standalone Mac suite, and reviewed remote tests passed. Original controller: 11 physical tests passed, 20,000 files reached receipt in 2.896 s. Loopback pull cleanup after 2,048 files took 416 ms in this run. |
| Second controller with `5cf8e143…` | All 11 physical tests passed from the ordinary SSH shell, plus independent 40-file streaming checks in both directions and four clean comparisons. Direct connections from the second Mac’s scheduler remain unqualified. |
| Streaming progress | A short Copy on the second Mac missed the first sample with data. Five startup intervals of 25 ms, stopping at the first bytes, preserved the live-progress assertion. Both Macs passed 202 Swift tests with 13 skips, the APFS image checks, and SSH exhaustion. Full-suite first bytes: 106 ms and 86 ms. |
| Separate APFS volume | Both local tests and the SSH exhaustion test passed, including one file, queued selections, and a streaming folder. The physical external drive case was skipped. |
| Review findings | Restored unlisted directories are withdrawn, sealed descendants are rechecked, moved private data survives cancellation, failed leader verification retains cleanup evidence, withdrawn names leave the final query, and remote special names participate in Mac collision checks. All focused regressions passed. |
| Local source path | Replacing the source parent while its descriptor still resolved the selected root left a public folder despite a reported error. Rechecking the endpoint path after the descendant pass stopped both ordinary and streaming publication and preserved the private tree. |
| Rejected optimizations | [Grouping four replies](docs/benchmarks.md#grouping-tiny-replies-at-the-ordered-reader) increased small-file reader wait and receipt time. [Sharing parent prefixes](docs/benchmarks.md#reusing-checked-parent-directories) saved 8.92% and 7.69% through receipt in two physical nested trials. Keep one reply at a time and exact parent matching. |
| [Tiny Thunderbolt writes](docs/benchmarks.md#buffering-tiny-thunderbolt-writes) | 64 verified copies. Buffering reduced reader waits, but paired receipt savings in the second trial were −0.33% nested and 4.94% flat. Keep immediate writes. |
| Physical capacity before the local path fix | All 11 two-Mac tests passed. The warm 400 GB push took 131.605 s (3.039 GB/s), plus 155.693 s for independent inventory and SHA-256. Three 4 GB mixed uploads reached a median 1.217 GB/s. Both throughput targets remain open. |
| Physical capacity with the local path fix and exact parent matching | The signed helper `0a157839…` matched on both Macs. All 11 tests passed. The 20,000-file sample reached receipt at 2.556 s. Warm 400 GB: 171.986 s (2.326 GB/s), plus 189.101 s for independent verification. Mixed uploads: median 1.108 GB/s. |
| Distinct mixed files | Six 4 GB streaming copies on the physical bridge passed independent inventory and SHA-256 checks. Upload median 1.007 GB/s, download median 1.140 GB/s. All 12 follow-up comparisons were clean, with the exact expected content read totals. |
| [Million-file physical push](docs/benchmarks.md#streaming-one-million-small-files) | Ready at 0.319 s, first send at 0.352 s, receipt at 236.108 s, and inspection at 244.055 s. Independent verification passed in 135.933 s. Fresh comparisons were clean at 32.367 and 33.061 s. Preparation passed; Copy and comparison remain over target. |

### Engine-12 reference, December 21, 2026

PairSync 0.16.0-dev (25d1), Whisk 0.4.0, engine-12. The two starting
revisions above both have working changes. The bundle passed strict signature
validation and the C header matched the linked library. The bundled and
physical peer helpers matched SHA-256
`fa6d0a8356f6e0aea7b9e2e28a020540848213247133461ea27fa15690dd05bd`.

| Check | Result |
|---|---|
| Whisk | Rust tests, formatting, strict Clippy with and without `profile-sync`, rustdoc, both Cargo examples, JSON, SSH, TLS, and the reviewed remote suite passed. Both Linux architectures cross-checked; runtime tests were on macOS. The standalone Mac suite passed seven tests and skipped its physical peer case. |
| PairSync release suite, private loopback SSH, warnings as errors | 195 passed, 13 environment-specific skips, zero failures |
| Local and SSH separate volume | Two local tests and one upload test passed on the disposable APFS image. Physical external disk test skipped. |
| Exhausted receiver | A 540 MB upload filled the small image with and without a queued sibling. Both preserved the previous receipt and selection, reported the space error, and left the destination unchanged. A fresh small copy succeeded on the same login. |
| Physical SSH and Thunderbolt | All 11 tests passed, including round trips, selected names, archive boundaries, and direct-route checks. |
| 400 GB Thunderbolt push | 2,000 distinct 200 MB files with shared APFS source blocks. Receipt and exit in 208.554 s (1.918 GB/s). Independent inventory and SHA-256 passed in another 263.310 s. Throughput target missed. |

## Targets and workload matrix

| Workload | Starting evidence | Acceptance target |
|---|---|---|
| 400 GB dense Thunderbolt | Clone-backed pushes 85.79–97.68 s | ≥4 GB/s; measure unique cold push and pull |
| Million tiny files through acknowledgment | 187.19 s | 90, 60, 45, then ≤30 s |
| Million fresh repeat | 23–27 s | ≤10 s; ≤1 s indexed only after continuity proof |
| Preparation | 14.54 s | ≤2 s |
| Mixed 4 GB payload | 3.92 s | ≤2 s and ≥2.5 GB/s (both require ≤1.600 s) |
| Cancellation, localized filtering, first progress | Measure separately | Normally ≤250, ≤100, and ≤125 ms respectively |
| 100,000 small files, 1% edited million, 100,000 Mirror deletions, multiple roots | Establish paired baselines | Apply adoption gate above |
| Empty, linked, sparse, protected, and interrupted trees | Route-specific tests | Zero unexpected changes or missing evidence |

The mixed workload transfers 4,000,000,000 bytes. A full comparison of the
unchanged copy reads 4,032,768,000 bytes per side including the first-block probes.

Use isolated recovery stores and fresh return destinations. Record warm and cold
trials separately. Never use an owner's working tree or backup as a benchmark.
Treat missing capacity, inaccessible peers, unavailable foreground automation, and
unverified durability as open gates.
