<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Consolidated benchmark results

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

The historical reports under this directory were measured when the project was named GitB.

The reports retain the original source commits and executable hashes for
the binaries that were measured. Some source commits predate the repository
history rewrite. The restored AGPL source tree has its own test checkpoint.

## Inventory diff delivery on 100,000 synthetic files (2027-01-01)

Linux x86-64, Intel Core i9-9880H, Rust 1.99.0, release CLI at
`41c30d6`. A local repository retained one unchanged model and 100 groups
of 1,000 files. Each file had a distinct identity and the same small
payload. The fixture used the library with larger setup limits to add
99 groups in one revision and the final group in the next. The measured
CLI used its ordinary limits. Setup and compilation are excluded.

The incremental comparison returned 1,000 additions in 20 pages of 50.
Separate invocations reopened the repository and recomputed the changes
for every page. Streaming computed the changes once. Wall time includes
process startup, JSON delivery, parsing, order checks and hashing. Both
modes ran once before timing. The first mode alternated between trials.

| Trial | Separate invocations (ms) | One stream (ms) |
| --- | ---: | ---: |
| 1 | 293.743 | 14.946 |
| 2 | 274.400 | 17.605 |
| 3 | 262.987 | 21.345 |
| 4 | 290.165 | 25.528 |
| 5 | 288.123 | 21.405 |
| Median | 288.123 | 21.345 |

The ratio of medians was 13.50. Every normalized page sequence produced
the same digest across both modes. A separate single stream from the
model-only revision returned 100,000 additions in 2,000 pages in 998.496 ms.
Only the incremental comparison was timed in both modes.

The benchmark covers metadata delivery with shared content and clustered
additions. It does not measure geometry, model objects, large distinct
payloads, network transfer or peak memory. Cache state and ambient load
were uncontrolled. The speedup includes avoiding repeated CLI startup.

Reproduce with
`cargo test --locked --release -p bimv-cli --test inventory_diff_benchmark -- --ignored --nocapture`.
See the [runner](../crates/bimv-cli/tests/inventory_diff_benchmark.rs)
and [fixture](../crates/bimv-cli/tests/inventory_diff_benchmark/fixture.rs).

## Visual comparison of native Casa revisions (2026-12-24)

Headless Chrome on Linux used SwiftShader WebGL2 and an unoptimized local
CLI build. Each retained v3 scene held 59 elements, 339 meshes and 12,956
triangles with partial host coverage. Each trial fetched both scenes on
loopback (1,510,916 bytes total) and selected the one changed element.

| Trial | Click to ready | Click to second animation callback | Change-row click dispatch |
| --- | ---: | ---: | ---: |
| First run, fresh browser profile | 523.3 ms | 530.9 ms | 0.6 ms |
| Median of five fresh pages in the same browser and service | 182.0 ms | 183.0 ms | 0.4 ms |

The frame callback measures scheduling. The selection column measures
synchronous click dispatch. Browser-reported JavaScript heap samples after
selection ranged from 5.36 to 12.00 MiB. Peak memory, decoded buffers, GPU
memory and host export time were outside this measurement. Filesystem caches
and ambient load were uncontrolled. This is a baseline for one small,
already archived revision pair.
[Raw measurements](benchmarks/web-casa-visual-comparison-2026-12-24.json)

## Spatial region transfers on Casa (2026-12-24)

The amended Casa revision was split into two closed regions along the
host X axis. A local Chrome WebGL2 check opened each block from the
region selector in a repository copy with the full detail scene removed.
Resource Timing recorded exactly one scene-block fetch per selection.

| View | Mesh parts | Scene bytes |
| --- | ---: | ---: |
| Complete export for the available host geometry | 339 | 755,458 |
| West region | 291 | 599,063 |
| East region | 81 | 374,384 |

Both tiles together transferred 973,447 bytes. The 33 shared mesh keys
had byte-identical mesh frames, and the union equaled the full export.
The regions preserve complete crossing elements, which explains the
extra transfer when both are opened. The host export omitted runtime
plugins. This check measured transfer size for one house, with no
large-model latency or memory measurement.

A follow-camera run with the same regional archive opened the east tile
first, then enabled camera following. The browser requested just the west
tile (599,063 bytes) while retaining the east tile in its verified cache.
The combined view listed all 59 elements once. Returning to the west-only
view required no tile request. These observations cover reuse within one
open revision.

A separate headless Chrome run opened the same revision directly from its
model file entry. It drew the east region with WebGL2 and enabled camera
following without using the region selector. Resource Timing recorded a
629-byte index and one 374,384-byte geometry block during initial display.
The west block was outside the initial selection and was not downloaded.
This run only measured the initial transfer for the Casa fixture.

For a two-revision comparison, a temporary repository held only the
east and west blocks for each Casa revision. Headless Chrome downloaded
the west block for the base and both intersecting blocks for the target.
The three geometry responses totaled 1,572,510 bytes. The two indexes
added 1,258 bytes and the two unavailable detail responses added 114 bytes,
excluding HTTP headers. WebGL2 displayed the moved sofa with the previous
geometry overlay. Clicking the sole changed element selected the sofa.
The legend reported 38 unchanged elements and 20 with unknown coverage.
The overlapping blocks account for redundant geometry in the target
transfer. This fixture does not establish performance for larger models.

## Streaming a BIMopen command capture into spatial blocks

A synthetic 26,441,158-byte capture contained 25,000 meshes and 250,000
triangles with fractional coordinates. A retained Casa archive supplied
the adapter declaration and revision anchor. The synthetic geometry
does not represent Casa. Each Linux release measurement staged, verified
and published 16 blocks in a fresh copy of the repository.

Both builds used the exact decimal-bound decoding from `e2df45f`.
The baseline used the capture reader and CLI attachment code at `c90fd7a`.
The streaming build used those paths at `6623d4e`. Four runs per build
alternated in before/after/after/before order twice, under ordinary OS
caches. GNU time measured elapsed time and whole-process peak RSS.

| Capture reader | Median peak RSS MiB | Median seconds | Elapsed range seconds |
| --- | ---: | ---: | ---: |
| In-memory capture | 65.17 | 1.225 | 0.77–1.43 |
| Single-pass file reader | 43.19 | 1.205 | 0.81–1.49 |

The median peak RSS fell by 33.7%. All eight runs produced the same
receipt, index and byte-identical block files. Geometry wire size remained
19,642,748 bytes. The elapsed ranges overlap. The run measures local
attachment on one synthetic capture and excludes host export, rendering
and network transfer.

## Host scene partition scale (2026-12-24)

A release build on Linux decoded synthetic BIMopen query JSON and
partitioned a grid with one triangle and one material part per element.
An independent wire check verified every block and checked that every
input UID appeared exactly once across the set.

| Elements | JSON decode | Partition and encode | Verify | Blocks | Wire MiB | Peak RSS MiB |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 100,000 | 0.34 s | 1.03 s | 0.33 s | 32 | 33.5 | 97.9 |
| 500,000 | 1.09 s | 5.03 s | 1.68 s | 128 | 167.5 | 477.1 |
| 1,000,000 | 2.13 s | 9.06 s | 2.26 s | 256 | 334.9 | 951.3 |

The largest block was 1,372,090 bytes. The sets at 500,000 and 1,000,000
elements exceeded the editor inbox's 128 MiB total wire budget even
though each block met its individual limit. The editor now permits a
higher local attachment budget when explicitly configured. The benchmark
above did not exercise attachment.
[Editor attachment limits](EDITOR-STDIO.md#attach-a-host-generated-spatial-scene)

Peak RSS includes constructing
the JSON arrays and verifying output. The benchmark excludes BIMopen
geometry generation, disk staging, network transfer and browser
rendering. The input triangles are much simpler than building elements.
[Raw measurements](benchmarks/spatial-partition-scale-2026-12-24.json)

## Editor attachment of one million spatial elements (2026-12-24)

The synthetic triangle grid was staged as 256 blocks totaling 351,187,040
bytes. This used a retained fixture revision for exercising the archive.
The geometry represented the synthetic grid. The editor verified and
published an index listing exactly one million mesh parts. The exact
retry returned the same receipt and index digest.

| Operation | Elapsed | Peak process RSS |
| --- | ---: | ---: |
| Producer JSON decode | 1.94 s | 950.5 MiB across the producer run |
| Producer partition, encode and inbox staging | 11.01 s | Included above |
| Editor default budget, refused with no published set | 1.58 s | 16.9 MiB |
| Editor with 512 MiB / 120 s budget, first attachment | 4.91 s | 16.7 MiB across both requests |
| Editor exact retry | 8.61 s | Included above |

The editor reads and validates bounded blocks. In this baseline, the retry
staged the supplied files before verifying the published set. The current
editor verifies both copies directly without restaging. This table does
not measure that change. The producer still materializes the
host JSON, which dominates this workload's peak process memory. The run
does not measure BIMopen regeneration, browser performance or real dense
models.

The read-only retry follow-up used the identical scene index and
receipt. Three retries took 4.74–5.28 seconds (5.25-second median)
and each added zero to the Linux process's storage-write counter.
The first attachment in the follow-up wrote 351,318,016 bytes and took
9.79 seconds. Each retry still read about 703 MB through system calls
to verify both copies. The earlier retry took 8.61 seconds on a separate
run. The first-attachment timings show that load was not controlled
between runs.
[Raw measurements](benchmarks/spatial-editor-attachment-2026-12-24.json)

## Buffered and streamed inputs for one million spatial elements (2026-12-24)

Both paths read the same 201,123,803 bytes of synthetic BIMopen JSON from
disk on Linux. Each mode had one parse-only run and two full runs in
separate processes. Full-run values are medians. All four full runs
produced the same ordered digest of 256 verified blocks.

| Input path | Decode-only time | Decode-only peak RSS | Full-run peak RSS |
| --- | ---: | ---: | ---: |
| Buffered JSON | 1.93 s | 792.5 MiB | 951.6 MiB |
| Streamed JSON | 2.21 s | 600.7 MiB | 951.4 MiB |

Streaming reduced the decode-only peak by 24%. The full-run peak was
effectively unchanged. The retained geometry and partition allocations
still overlap after decoding, even when the JSON buffers are absent.
The test did not attribute those allocations by type. The producer's
input interface still needs a host capable of supplying streams.

A follow-up release run replaced the partition's per-element allocations
with one contiguous part index and a compact entry per element. The
full-run peak fell from the 951.4 MiB streamed baseline to 660.8 MiB
(31% lower). Partition and encoding took 6.73 seconds versus the 7.94
second baseline median. It produced the same ordered digest of verified
blocks. The follow-up is one run and its timings are indicative.
[Raw measurements](benchmarks/spatial-stream-readers-2026-12-24.json)

## Reopening a retained view (2026-12-03)

The viewer can retain one verified small model when returning to the project.
The same two house scenes were measured with software WebGL. Each revision
and variant ran five cold and warm pairs with alternating order. Warm trials
reopened the same revision within the same page after changing its
orientation, selecting one element and allowing a 500 ms settling interval.

Median time from opening the model entry to its next animation-frame callback,
in milliseconds:

| Scene | Objects | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|---:|
| House original | 35 | 513.9 | 526.7 | 190.7 | 11.7 |
| House edited | 36 | 514.9 | 515.8 | 222.6 | 13.8 |

The candidate issued no scene request on the ten warm reopens and preserved
both camera orientation and selection. Both house scenes fit the retention
budget and have partial coverage. A cache miss or a view outside that budget
still uses the ordinary load path. The callback is a frame scheduling proxy.
[Raw measurements and source hashes](benchmarks/web-local-model-reopen-2026-12-03.json)

## Local viewer on retained model revisions (2026-12-03)

The release CLI served two exact revisions of a house to a headless browser
using the SwiftShader software backend on Linux. Each variant ran five
cold and warm pairs per scene. Cold runs opened a new browser profile and
service. Warm runs reopened the same model from the same page. Filesystem
caches and ambient load were uncontrolled.

The table reports median milliseconds from opening the model entry until the
controls became usable or the view reported unavailable. The candidate opens
WebGL after accepting a descriptor for the selected revision.

| Scene | Objects | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|---:|
| House original | 35 | 829.6 | 510.6 | 105.0 | 200.0 |
| House edited | 36 | 836.6 | 740.8 | 123.0 | 144.8 |
| House edited, scene unavailable | — | 493.5 | 12.4 | 282.0 | 2.2 |

Available scenes transferred 495,659 and 505,429 bytes in roughly 5–21 ms
across the reported medians. A cold WebGL context took about 460–624 ms.
The candidate made zero WebGL context requests for the unavailable scene.
In that case the cold next-animation-frame callback had a median of 493.7
ms before and 222.1 ms after. This is a frame scheduling proxy.

The candidate's warm ready medians increased on both available scenes.
For the original revision its five warm samples ranged from
25.3–219.9 ms. On the candidate
the first orientation change reached the next animation-frame callback in
roughly 3–12 ms by median. Selecting an element from the list took 102–347
ms by median. The BIMopen Versions service high-water RSS stayed below 15 MiB in all
available-scene trials. Browser process-tree PSS after the candidate's warm
trials was about 368–373 MiB by median, including browser overhead.

Both revisions have partial geometry coverage. These results cover a small
real model and software WebGL. Production comparison with permanent element
identities, GPU picking, pan and orbit latency under load, browser peak memory
and large buildings remain separate qualification work.
[Raw measurements and source hashes](benchmarks/web-local-model-load-2026-12-03.json)

## WebGL scene uploads (2026-12-03)

On Linux with an Intel Core i9-9880H, a headless Chromium-based browser used
WebGL 2 through the SwiftShader software backend. Each variant submitted the
same predecoded geometry and waited for the graphics command queue. The
table reports the median of seven runs with alternating order. Upload calls
count `bufferSubData` separately from the timed runs.

| Scene | Objects | Uploads before | Uploads after | Before (ms) | After (ms) |
|---|---:|---:|---:|---:|---:|
| House (partial) | 36 | 108 | 15 | 5.0 | 2.3 |
| Synthetic triangles | 1,000 | 3,000 | 3 | 7.6 | 1.4 |
| Synthetic triangles | 10,000 | 30,000 | 12 | 46.7 | 9.5 |
| Synthetic triangles | 100,000 | 300,000 | 111 | 255.1 | 56.9 |

Both implementations upload the same geometry and color payload. The house
fixture contains 36 objects and has partial coverage. The synthetic rows
use one triangle per element. These measurements cover mesh submission only.
Full scene loading, GPU memory, drawing, interaction latency and large real
models require separate qualification.
[Raw measurements and source hashes](benchmarks/webgl-scene-upload-2026-12-03.json)

## Grouped scene comparison with sparse changes

Node.js 22.22.1 on Linux (Intel Core i9-9880H) compared two predecoded
synthetic scenes of 100,000 elements and 125,000 mesh parts each. One
quarter of the elements had two parts and each part contained one triangle.
The fixture included reordered parts, 400 translations and 400 additional
presentation-only changes. Seven timed trials per implementation
alternated run order after warm-up. Timing covers classification of the
already grouped elements and dispatch of change events, including
cooperative yields.

| Implementation | Median (ms) | Range (ms) |
| --- | ---: | ---: |
| Baseline (`50627cf`) | 799.46 | 742.27–1,010.15 |
| Direct comparison for aligned parts | 144.64 | 134.01–174.15 |

Every trial produced 99,200 unchanged elements and 800 modified elements,
with the same ordered change list and the same previous mesh keys for the
400 moved elements. The measurement excludes scene loading, decoding,
grouping, graphics uploads and rendering.

## Full browser scene loads (2026-12-03)

The release CLI served one real scene and three synthetic scenes over
loopback to headless Chromium with software WebGL (SwiftShader). Each
workload ran three times with a new browser profile and server process.
The scene file was supplied at startup, so the timings begin after the
server has opened and verified it. The browser received and decoded the
scene, uploaded geometry, and displayed the normal viewer. No coarse preview
was supplied.

| Scene | Objects | Wire bytes | Open to next frame (ms) | Request (ms) | Browser PSS (MiB) | Server peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| House edited (partial) | 36 | 505,429 | 532.6 | 2.2 | 446.5 | 14.5 |
| Synthetic triangle grid | 1,000 | 85,607 | 677.5 | 1.8 | 415.6 | 13.8 |
| Synthetic triangle grid | 10,000 | 850,610 | 804.2 | 2.5 | 430.5 | 14.9 |
| Synthetic triangle grid | 100,000 | 8,500,611 | 1,180.6 | 1,076.3 | 498.5 | 26.4 |

Values are medians. A frame callback measures scheduling, not display
presentation. Request duration is measured by Chromium and can overlap
rendering setup or reflect browser backpressure. Browser PSS is the
process-tree snapshot after interaction, not a high-water mark or a
measurement of VRAM. On the 100,000-object scene, the three cold frame
samples were 1,026.7, 1,180.6 and 1,282.6 ms. An orientation change reached
the next frame callback in 14.0 ms by median, and selection from the
element list reached it in 250.8 ms.

Synthetic elements are single triangles and have no properties. These
runs establish a full browser load for that workload; they do not
qualify large buildings, scene generation, GPU picking, remote network
capacity, or peak browser memory.
[Raw measurements and source hashes](benchmarks/web-full-scene-load-2026-12-03.json)

## Viewer scene decoding (2026-12-03)

The viewer parser was run in Node.js on Linux, using 64 KiB input chunks
and seven timed pairs with alternating order after two warmup pairs.
The candidate uses chunk views for contiguous reads and groups the mesh
body into a single read. Both variants validate the same bounds, indices
and completion marker. The times below cover decoding only.

| Scene | Objects | Wire bytes | Before (ms) | After (ms) |
|---|---:|---:|---:|---:|
| House edited (partial) | 36 | 505,429 | 29.6 | 30.8 |
| Synthetic triangles | 1,000 | 81,203 | 16.2 | 9.4 |
| Synthetic triangles | 10,000 | 810,204 | 165.6 | 91.6 |
| Synthetic triangles | 100,000 | 8,100,205 | 1,848.8 | 998.9 |

The house sample showed no improvement. The synthetic rows use one
triangle per element. The test does not include HTTP, WebGL, camera
interaction, scene generation, or browser peak memory. Larger measured
building fixtures are still needed for a capacity claim.
[Raw measurements and source hashes](benchmarks/web-scene-decode-2026-12-03.json)

## Disk-backed staged import and full replacement (2026-12-01)

The release example `bimv-core/examples/staged_record_import_scale.rs`
measured a synthetic exact-record adapter on an Intel Core i9-9880H
(8 cores / 16 threads), Linux x86-64, with temporary data and the repository
on the local NVMe ext4 filesystem. Each run used one sample, an 8-GiB
logical operation-staging budget, a separate 8-GiB payload-spool cap, and
up to 3,600 seconds per operation. The logical budget does not cap aggregate
physical temporary usage or redb overhead. The workload
contains small opaque records; it has no BIM geometry, network traffic or
editor process. Initial import includes record staging. Replacement timings
include staging the complete projection; the exact replay also verifies the
complete retained projection. Snapshot opening traverses the complete model.

| Records | Initial import s | Snapshot open s | Unchanged replace s | One-record replace s | Exact replay s | Peak RSS MiB | Repository bytes |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 2.48 | 0.53 | 1.56 | 1.57 | 2.81 | 67 | 33,689,600 |
| 1,000,000 | 29.99 | 6.31 | 21.45 | 21.48 | 36.51 | 500 | 538,972,160 |
| 10,000,000 | 423.03 | 126.63 | 339.21 | 345.36 | 630.65 | 2,285 | 4,294,971,392 |

All runs verified three sampled values and the branch head; the ten-million
run also verified exact replay. The observed one-record replacement still
scans the full staged projection and snapshot, so its time grows with model
size. The bounded disk indexes keep peak RSS substantially below a full
in-memory record map, at the cost of heavy temporary disk traffic. GNU
`time -v` reported 485,963,536 filesystem output blocks (512 bytes each),
about 232 GiB or 58 times the final repository file size, across the complete
ten-million run. This is a process-wide kernel counter, not an estimate of
persistent repository growth. These are single-run
observations, not a performance qualification across operating systems,
storage devices or production BIM models.

Release example SHA-256
`2ed679e92e81895cff92f0af1e16ee7471c82e163ce08b6c283d40856cd2ee7f`.

The table above is the baseline before two follow-ups: replacing separate
redb duplicate lookups and inserts with one insert that inspects any replaced
row, and making temporary-index transactions non-durable. The latter is safe
for these private disposable indexes: a process or power failure discards
them before a repository publication can use them. The updated code was
remeasured on the same filesystem:

| Records | Initial import s | Snapshot open s | Unchanged replace s | One-record replace s | Exact replay s | Peak RSS MiB |
|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 2.22 | 0.50 | 1.37 | 1.42 | 2.55 | 76 |
| 1,000,000 | 25.90 | 6.33 | 17.29 | 17.28 | 32.33 | 1,066 |
| 10,000,000 | 369.35 | 128.85 | 273.23 | 276.43 | 549.35 | 2,193 |

All three updated runs verified sampled values, branch heads and exact replay.
At ten million records, the process-wide output counter fell from about
232 GiB to 39.4 GiB; the repository file size stayed 4,294,971,392 bytes.
Peak RSS was 2,193 MiB. The complete `bimv-core` suite and the targeted
4,100-record multi-batch replacement tests pass on this code. These are still
single Linux measurements, not cross-platform or production BIM qualification.
During the ten-million run, a spot check found 9.3 GiB under the benchmark's
temporary root while initial import was still running; the maximum was not
continuously sampled. This includes the repository database and temporary
files, and shows why the 8-GiB logical staging budget is not an aggregate
physical disk quota.

Updated release example SHA-256
`52ea8684416bb40e9ae7a578e9cec70498148580770a7e2591cb67398bee626e`.

## Shared-staging accounting smoke check (2026-12-01)

After the shared staging budget was extended to include the encoded-record
buffer through index admission and the temporary index-address copies and
decoded row lifetimes, the current release example was run with 100,000
synthetic records. The binary was built from commit `4055ce81718852c48e9e2d67c3a49297f6fadea0`
and timed directly after compilation, excluding Cargo and compiler memory.
It ran on an Intel Core i9-9880H under Linux x86-64. The benchmark's default
temporary directory and repository were on `/tmp`, which is a `tmpfs` in this
environment; these timings must not be compared directly with the earlier
NVMe measurements above.

| Records | Initial import s | Snapshot open s | Unchanged replace s | One-record replace s | Exact replay s | Peak RSS MiB | Repository bytes |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 2.047 | 0.499 | 1.258 | 1.271 | 2.435 | 76.7 | 33,689,600 |

All three sampled values, the branch head and exact replay were verified.
The run completed in 7.52 seconds wall time. It is a single 100k accounting
smoke check on memory-backed temporary storage, not a 10M timing refresh,
NVMe performance result, or cross-platform or production BIM qualification.
The exact release executable SHA-256 was
`bd3cff790fab593917f79a71d74eb96e182eee752a8cedfa554fdc7e7e50115f`.

A follow-up run after the temporary index owners began releasing their exact
staging reservations measured commit
`3f9541efff9a247e94de999a9c1e322c11abb584`:

| Records | Initial import s | Snapshot open s | Unchanged replace s | One-record replace s | Exact replay s | Peak RSS MiB | Repository bytes |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 2.038 | 0.494 | 1.243 | 1.251 | 2.384 | 76.7 | 33,689,600 |

The follow-up again verified three samples, branch head and exact replay; it
completed in 7.42 seconds wall time on the same `tmpfs` setup. The executable
SHA-256 was
`8cf7f102d05e37d7e2c3616c0e7ab5b3c8baaadbea9cf05664dd8a5dc37a72cf`.

## Ten-million-record repeat (2026-12-01)

A later release run of the same synthetic workload completed all phases and
verified the branch head, three sampled records and exact replay. It used the
same local NVMe filesystem and 8-GiB logical staging limit:

| Records | Initial import s | Snapshot open s | Unchanged replace s | One-record replace s | Exact replay s | Repository bytes |
|---:|---:|---:|---:|---:|---:|---:|
| 10,000,000 | 337.79 | 118.25 | 257.22 | 260.71 | 517.37 | 4,294,971,392 |

This run used source commit `3f4f8dd6a16dbd112e36ae043869e203ba522127`.
It predates the subsequent change that keeps the encoded-record buffer charged
to the shared staging budget through index admission, so it is not a timing
measurement of that correction. Peak RSS and process-wide filesystem output
were not captured in this run.

Release example SHA-256
`6acd64f2ca4868b491c78d888c5fe267dd6844a4d1a9d2054018f80a462b49b9`.

### Current-source run after shared-staging accounting (2026-12-01)

The current release example was rebuilt from commit
`6e10d4485a0b221cb36a03fd054a0f51fa8ab131` and run on the same local NVMe
ext4 filesystem, with its private temporary repository under the repository's
`target` directory because `/tmp` is a tmpfs with only 7.8 GiB free. No other
build process was active at the start. The 8-GiB operation-staging cap and
separate 8-GiB payload-spool cap were unchanged. The run checked three samples, the
branch head and exact replay.

| Records | Initial import s | Snapshot open s | Unchanged replace s | One-record replace s | Exact replay s | Peak RSS MiB | Repository bytes |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 10,000,000 | 342.12 | 121.54 | 263.08 | 267.08 | 530.57 | 2,193 | 4,294,971,392 |

The complete process took 1,525.38 seconds (25 minutes 25.38 seconds) and
reported 83,565,664 filesystem output blocks of 512 bytes, or 39.85 GiB. A
few temporary-directory spot checks reached 6.9 GB; that is not a continuous
peak-disk measurement. This confirms that the updated shared-staging code can
complete the synthetic 10M path on this Linux/NVMe host, with similar peak
RSS and phase times to the older run. It remains one exact-record fixture,
not BIM geometry, editor interaction, multi-user load, cross-platform or
production-capacity qualification. Full staging/import and replay still take
minutes, and a one-record replacement scans the full projection.

Release example SHA-256
`c18dba7aee010b7ae0a4f4fd40f0efbffeaa324c9a6945eaec8555606d99043f`.

### Repeat at 10 million records (2026-12-01)

A second release run was built from signed commit
`d1a1c00693b9beeb21832cd8a7a57f0886a30e93`. The generic staging source is
unchanged from the preceding current-source run. It used the same Intel
i9-9880H and NVMe ext4 filesystem, with its private temporary repository under
`target`; no Cargo build was active at the start. The workload and logical and
spool limits are unchanged. The full process exited successfully after
verifying three values, the branch head and exact replay.

| Records | Initial import s | Snapshot open s | Unchanged replace s | One-record replace s | Exact replay s | Peak RSS MiB | Repository bytes |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 10,000,000 | 349.77 | 124.43 | 270.95 | 271.98 | 540.82 | 2,193 | 4,294,971,392 |

GNU `time -v` measured 1,558.96 seconds total and 86,866,208 process-wide
filesystem output blocks of 512 bytes (41.42 GiB). Spot checks reached 6.9 GB
of temporary files, but peak disk use was not continuously sampled. Compared
with the preceding single run, phase times are about 2–3% higher with the same
rounded peak RSS. Two samples do not establish repeatability or explain the
filesystem-output difference. The result remains a synthetic exact-record
probe, not production BIM geometry, editor, network, multi-user, cross-platform
or power-loss qualification.

Release executable SHA-256
`b39e1f56cc0b2565244cec7555a3bc5dba9bfb60814308b2c74556527d5ec5ac`.
Raw result and source fingerprints: [repeat report](benchmarks/staged-record-import-scale-10m-repeat-2026-12-01.json).

## Compare a selected view (2026-11-14)

The Linux x86-64 release build used the [retained edit fixtures](#recover-a-retained-incremental-editor-save-2026-11-14)
to compare 256 projected IDs, including the one changed record. The timer
covers the pipe round trip after the editor's greeting. Each size used a
fresh process, one first request and five immediate repeats, with ordinary
filesystem caching. The selected records' payloads were left unread.

| Model records | Selected records | First ms | Repeat median ms | Repeat maximum ms |
|---:|---:|---:|---:|---:|
| 100,000 | 256 | 18.62 | 12.38 | 13.19 |
| 500,000 | 256 | 22.74 | 14.81 | 15.43 |
| 1,000,000 | 256 | 29.37 | 17.82 | 19.10 |
| 10,000,000 | 256 | 46.09 | 22.66 | 24.64 |

Every observation returned the expected change and exact endpoint revisions.
The working head and protected witness stayed unchanged. These synthetic
results cover commitment comparison. They exclude model rendering, discovery
of the viewport selection and later payload retrieval.

Release executable SHA-256 `57fe94caa692e433b0b00e38e34463aa9e12b46ac8e64d932c2244436cbe29ec`.

## Recover a retained incremental editor save (2026-11-14)

The Linux x86-64 release builds ran against identical repository copies
from the [initial import workload](#initial-editor-record-import-2026-11-14).
Each copy contained one additional revision that overwrote the value for
key zero. Each observation used a fresh editor process. Timers begin
after the ready greeting and cover the `recover_edit` pipe round trip.
The earlier build ran once before five runs of the updated build at each
size, with ordinary uncontrolled filesystem caching. Both builds used
the same explicit baseline limits at each size.

| Base records | Earlier ms | Updated median ms | Updated maximum ms |
|---:|---:|---:|---:|
| 100,000 | 1,033.38 | 0.636 | 0.673 |
| 500,000 | 5,669.71 | 0.741 | 0.906 |
| 1,000,000 | 11,533.27 | 0.825 | 1.018 |
| 10,000,000 | 112,470.08 | 0.937 | 1.082 |

Every observation returned the original revision with `replayed: true`.
The working head and protected witness stayed unchanged. These timings
cover one retained edit with one affected record. Opening an edit session,
verifying a receipt miss, and retrying a full initial import have separate
costs.

The earlier executable from `3bc581d` had SHA-256
`1e5c703c0ce5c757f5e9efa8bc669aa0b8724af38305374bd96f04c73da87be6`.
The updated executable had SHA-256
`aa26576696b76f540d902d331f5b260d8a4dec77d55f356642375d7f0bc2d250`.

## Initial editor record import (2026-11-14)

The Linux x86-64 release build read a [host projection stream](EDITOR-STDIO.md#import-the-first-editable-version)
from a local file on an Intel Core i9-9880H. Each record had the ASCII
namespace `elements`, an eight-byte big-endian sequence key starting at
zero, and an eight-byte value equal to that key. The declaration used
adapter ID `it.bimopen.versions.benchmark`, lineage `initial-import-benchmark`,
identity scheme `synthetic-permanent` with permanent-birth identity, and
version `1` throughout. It declared exact record reconstruction and
incremental batches. The command ran once
against a fresh `main` branch and once more with the same transaction ID,
message and stream. Timings include process startup, stdin reading, staging,
and native publication or retained receipt verification. Stream generation
and repository initialization are outside the timers.

The benchmark used the default limits through one million records.
The ten-million-record run used `--max-records 10000000`,
`--max-bytes 1073741824`, `--max-staging-bytes 4294967296` and
`--max-seconds 1200`.

| Model records | Input bytes | Initial seconds | Initial peak RSS (MiB) | Retry seconds | Retry peak RSS (MiB) |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 5,800,159 | 2.06 | 108.6 | 1.89 | 76.4 |
| 500,000 | 29,000,159 | 10.01 | 473.8 | 10.42 | 338.9 |
| 1,000,000 | 58,000,159 | 20.94 | 930.4 | 21.67 | 667.8 |
| 10,000,000 | 580,000,159 | 302.03 | 6,435.0 | 482.46 | 4,428.4 |

Each successful retry returned the original revision. The live branch tip
matched that revision after both calls. GNU time measured process peak RSS.
These are individual observations with uncontrolled filesystem caching.
The workload is a complete initial save of small synthetic records. Normal
incremental editor saves and the first editor baseline opening have separate
costs. Exact import retry rereads the stream and verifies the retained
projection.

Release executable SHA-256 `1e5c703c0ce5c757f5e9efa8bc669aa0b8724af38305374bd96f04c73da87be6`.

## Retained structured integration retry (2026-11-13)

A Linux x86-64 release build retried a completed Integration with
default limits on four [structured fixtures](#structured-workflow-cli-integration-2026-11-09).
Each fixture had six affected records and one edited choice. Timers
include startup, repository opening and JSON decoding. Each repeat
started a new CLI process with ordinary filesystem caching.

| Model records | First ms | Repeat median ms | Repeat maximum ms |
|---:|---:|---:|---:|
| 100,000 | 9.26 | 9.13 | 9.40 |
| 500,000 | 9.24 | 9.47 | 10.08 |
| 1,000,000 | 10.23 | 10.23 | 11.02 |
| 10,000,000 | 11.97 | 12.09 | 13.89 |

All eleven calls per fixture returned the original model and workspace
revisions and the original choice digest. A changed message with the same
transaction IDs was refused. The protected witness stayed byte-identical
throughout. These timings cover retained Integration with a small
changeset and a short workspace history. Fresh finalization and
LinearReplay have separate paths.

## Affected-record conflict listing (2026-11-10)

Two Linux x86-64 debug runs requested the first editor conflict page
on copies of the same 100,000-record structured fixture. The timer
includes the pipe round trip and excludes setup and workspace start.
The fixture has six affected records and one unresolved conflict.
The complete model opening took 6,800.26 ms for that request. The
affected-record walk took 28.00 ms. Both runs checked the conflict
count and later verified the resolved preview against the same
retained result.

The Linux x86-64 release probe then opened separate CLI processes
against the original and resolved checkpoints of the
[structured fixtures](#structured-workflow-cli-integration-2026-11-09).
Each timer includes startup, repository opening and decoding one
conflict page. Each fixture has one conflict among six affected records.

| Model records | First unresolved ms | First resolved ms | Resolved repeat median ms | Resolved repeat maximum ms |
|---:|---:|---:|---:|---:|
| 100,000 | 8.28 | 8.11 | 8.29 | 9.38 |
| 500,000 | 8.49 | 9.41 | 8.58 | 9.74 |
| 1,000,000 | 10.22 | 11.02 | 11.11 | 12.07 |
| 10,000,000 | 11.29 | 10.72 | 10.81 | 11.49 |

Ten repeats at each resolved checkpoint returned identical pages.
The conflict matched the original full-opening report, with
`choice_recorded` updated at the resolved checkpoint. An independent
hash of each alternative read at its exact endpoint matched the page.
The protected witness remained byte-identical at every size.
These observations cover a sparse conflict set and short synthetic
histories with uncontrolled filesystem caching.

## Point-checked workflow choice (2026-11-10)

Two Linux x86-64 debug runs saved the same edited conflict choice
on separate copies of the 100,000-record structured fixture. Each
supervised owner had previously previewed the same six affected records.
The timed request was the first choice and included the pipe round
trip and durable workspace update. Repository setup and the preceding
preview requests were outside the timer.

| Choice path | Observed ms |
|---|---:|
| Complete endpoint opening and merge plan | 6,895.22 |
| Exact conflict and declaration reads | 38.83 |

Both runs verified all six predicted BLOB identities against the retained
final model and checked that the two model branches stayed at the
original revisions. The observations cover one edited choice in a short
synthetic history with ordinary filesystem caching.

## Affected-record workflow preview (2026-11-10)

The Linux x86-64 debug probe repeated the
[100,000-record editor comparison](#structured-editor-preview-2026-11-10)
using the same six-row fixture and pipe requests. The preview now verifies
the workspace, declarations, both change traversals and the affected BLOBs
without opening complete model snapshots.

| Editor request | Complete model opening path ms | Affected-record path ms |
|---|---:|---:|
| First preview, before a choice | 6,825.00 | 31.19 |
| Repeat preview, before a choice, median of 10 | 74.38 | 22.68 |
| First preview after saving the choice | 78.69 | 24.10 |
| Repeat preview with the choice retained, median of 10 | 79.55 | 23.90 |

Both runs checked all six predictions against the same retained result.
Both measured builds opened complete snapshots when saving a choice or
finishing.
The two debug runs were sequential with ordinary filesystem caching.

The Linux x86-64 release probe then used
`workflow preview` with default limits on the retained resolved
checkpoint of each [structured workflow fixture](#structured-workflow-cli-integration-2026-11-09).
Each timer includes starting a separate CLI process, opening the repository
and decoding the JSON response. The filesystem cache was uncontrolled.

| Model records | First ms | Repeat median ms | Repeat maximum ms |
|---:|---:|---:|---:|
| 100,000 | 7.92 | 8.17 | 9.53 |
| 500,000 | 30.05 | 8.23 | 9.30 |
| 1,000,000 | 42.40 | 10.17 | 34.59 |
| 10,000,000 | 15.61 | 10.88 | 15.43 |

Ten repeats per fixture returned identical pages. A separate bounded
read and independent BLOB hash checked all six predictions against
each retained final model. The protected witness of every replica
remained byte-identical. This measures sparse previews of short
synthetic histories. It excludes geometry, full model opening and
publication.

## Structured editor preview (2026-11-10)

A Linux x86-64 debug build used the supervised editor on a local copy
of the 100,000-record structured integration fixture. The exact
endpoints produced six affected rows and one conflict. The first
preview included opening and verifying all three selected models.
Subsequent previews reused that opening while auditing the requested
workspace and rebuilding its bounded record plan. The timers include
the pipe round trip and exclude repository startup, fixture setup and
the separate request that saved the edited conflict choice.

| Request | Samples | Observed or median ms | Maximum repeat ms |
|---|---:|---:|---:|
| First preview, before a choice | 1 | 6,825.00 | — |
| Repeat preview, before a choice | 10 | 74.38 | 77.17 |
| First preview after saving the choice | 1 | 78.69 | — |
| Repeat preview with the choice retained | 10 | 79.55 | 86.41 |

The resolved preview predicted one addition, three modifications, one
removal and one unchanged row. An independent hash of each returned
record in the retained fixture result matched every predicted BLOB
identity, including the edited choice and the absent row. Both model
branch tips and the protected witness stayed identical during previews.
The run measures a sparse synthetic plan in debug mode without adapter
semantics or geometry.

## Selected editor record pages (2026-11-10)

A Linux x86-64 release build read a fixed selection of 256 scattered IDs
from the exact merge revision of each [structured workflow fixture](#structured-workflow-cli-integration-2026-11-09).
Each selection covers added, changed, removed and unchanged records.
Each timed batch uses one `read_values` request. The equivalent point
series sends 256 successive `read_value` requests in the same order.
Timers include pipe traffic and client decoding, excluding repository
opening. Twenty repeat pairs alternate which method runs first.

| Model records | First page ms | Repeat page median ms | Repeat page p95 ms | Repeat point series median ms | Repeat point series p95 ms |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 13.65 | 8.14 | 8.64 | 52.77 | 56.40 |
| 500,000 | 399.78 | 9.61 | 10.76 | 53.21 | 58.69 |
| 1,000,000 | 546.83 | 10.47 | 12.40 | 55.54 | 69.30 |
| 10,000,000 | 36.41 | 14.75 | 16.62 | 60.11 | 64.52 |

An independent oracle regenerated the expected address projections, BLOB
hashes and payloads and checked every page and point result. Each replica's
protected witness remained byte-identical. The first page uses the existing
filesystem cache state, which was not controlled across fixtures. The
measurements cover small synthetic records and protocol round trips. They
exclude adapter dependency discovery, geometry and drawing.

## Background editor comparison (2026-11-10)

One Linux x86-64 release run compared two exact retained revisions.
The comparison branch added 80,000 synthetic records over eight saves.
Timers include the pipe round trip and exclude fixture creation and
repository opening. The ready time includes polling for the first
page, with a 1 ms sleep between polls.

| Request or observation | Samples | Observed or median ms | p95 ms |
|---|---:|---:|---:|
| Start accepted | 1 | 0.225 | — |
| Start through first ready page | 1 | 356.88 | — |
| Read a branch head between running polls | 230 | 0.243 | 0.300 |
| Durably create a branch between running polls | 1 | 8.19 | — |
| Cancel accepted in a second comparison | 1 | 0.203 | — |
| Cancel acknowledgement through observed stop | 1 | 0.184 | — |

The comparison read 80,026 nodes and 6,881,404 encoded node bytes.
An independent oracle checked all 80,000 rows and their BLOB identities
across the returned pages. The cancelled job returned no page, and
branch heads matched the expected revisions. The run covers local
record comparison without geometry, on one Linux host.

## Editor record history (2026-11-10)

A Linux x86-64 debug build traced one projected record on two local
fixtures. The linear fixture added one independent record in each
of 512 revisions. The wide case used the retained integration fixture
with 10 million synthetic records and four reachable revisions.
Each row below includes one first request after the ready frame and
twenty repeat requests with the graph order already selected.

| Fixture | Revisions scanned | Changed rows | Tree steps | Node reads | First ms | Repeat median ms | Repeat p95 ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| Linear, 512 revisions | 512 | 1 | 2,315 | 512 | 43.59 | 22.52 | 25.41 |
| Wide, 10 million records | 4 | 4 | 108 | 108 | 13.24 | 3.41 | 3.60 |

Exact point reads outside the timers verified every returned identity
and parent classification. The protected witnesses remained identical.
The wide result exercises point lookup in a large model with a short
history. The linear result exercises unchanged history scanning in a
small model. Both measurements exclude repository opening.

The wide case was also measured using the Linux release build after
the debug run, with filesystem caches left warm. The process reached
its ready frame in 4.48 ms. The first query took 1.09 ms and twenty
repeats took 0.38 ms median and 0.49 ms p95. The complete parsed result
matched the debug run. During the earlier debug open, the process was
still reading the large database after 118 seconds. redb traverses
allocated pages for its debug allocator checks during writable open.
Controlled cold startup timings require separate measurements.

## Record history with shared tree paths

A Linux release probe (Intel Core i9-9880H, Rust 1.99.0) compared the
baseline implementation at `64faf8b` with the shared path cache at
`774358e`. Both ran in the same process, on the same repository with
1,000,000 synthetic records and 513 linear revisions. The present
record was created in the initial revision and edited four times.
The remaining revisions updated records at the other end of the key
range. Each lookup alternated the order of the two implementations
over 21 warm runs.

| Selected record | Changed rows | Baseline median (ms) | Cached median (ms) | Baseline range (ms) | Cached range (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Present | 5 | 5.00 | 4.16 | 3.52–5.89 | 2.80–4.64 |
| Absent | 0 | 4.74 | 4.29 | 3.36–5.31 | 2.96–4.58 |

Every returned page matched exactly, including 8,208 logical tree
steps and 588 actual node reads per scan. The cache reduces repeated
decoded-node traversal. The measurement covers the native record scan
with warm filesystem caches and excludes repository startup, graph
ordering, transport and model visualization. The observed ranges overlap.

## Editor revision compensation (2026-11-10)

A Linux x86-64 debug build selected revision 128 for compensation
at the tip of a 512-revision linear fixture. Each revision had added
one independent record. The supervised process timed one first
preview and one durable apply, then measured twenty identical
previews of the checked selection and twenty exact receipt retries.
Times include the pipe round trip.

| Request | Samples | Observed or median ms | p95 ms |
|---|---:|---:|---:|
| First preview, including ancestry and comparison | 1 | 24.19 | — |
| Reuse the checked preview | 20 | 0.60 | 0.67 |
| Apply with the preview already checked | 1 | 18.28 | — |
| Retry the exact compensation | 20 | 2.36 | 2.75 |

The selected record was removed at the new head, remained present at
the original revision, and the latest unrelated record was retained.
All retries returned the original receipt identity. This fixture
measures compensation of one record in a local linear history.

## Editor branch discovery and creation (2026-11-10)

A Linux x86-64 debug build used one supervised editor process to
create 512 branches at the same retained revision. It then paged the
513 live references five times. Each timed page held 128 rows and
the final one-row continuation was checked separately.

| Request | Samples | Median ms | p95 ms |
|---|---:|---:|---:|
| Create one durable local branch | 512 | 16.14 | 19.35 |
| List one page of branch references | 20 | 2.35 | 2.67 |

Native verification before and after reported the same three model
objects, object bytes, revision count and transaction count. All new
branches pointed to the selected revision. These observations measure
local reference metadata and durability through the editor pipe.

## Editor revision history pages (2026-11-10)

Two Linux x86-64 debug builds read a local fixture with 512 linear
revisions and one small record change per revision. Each timed page
contained 128 rows. The standalone history runs used the same tip
and alternated the binaries in groups of five. Each mode contributed
ten observations, including process startup and the graph walk.

| Request | Median ms | p95 ms |
|---|---:|---:|
| Standalone DAG history with separate metadata reads | 153.06 | 160.79 |
| Standalone DAG history with one batched metadata read | 60.75 | 67.27 |
| Editor history after selecting the tip | 6.69 | 7.38 |

The editor measurement includes 20 pipe round trips cycling through
the four pages. The first editor request, including the graph walk
after startup, took 31.28 ms. Every editor page matched the fixture's
revision and parent order. This measures local revision metadata and
leaves long and densely merged histories for separate qualification.

### Alternating between two editor history tips

Two Linux release builds from the same source tree compared the single-tip
cache with the two-tip cache. The only source difference was
`editor_history.rs` before and after commit `5891107`. Two branches each
had 1,088 reachable revisions: 1,024 shared revisions and 64 exclusive ones.

Each build served two fresh connections in before/after/after/before order.
Within a connection, one initial request per tip warmed the process and was
excluded. The next 32 requests alternated tips and cycled through the
first eight 128-row pages. Times include the pipe round trip. All replies
matched between builds, and revision IDs and parent links matched the
fixture.

| Cache | Samples | Median ms | p95 ms | Range ms |
| --- | ---: | ---: | ---: | ---: |
| Single tip | 64 | 4.783 | 5.524 | 4.542–6.574 |
| Two tips | 64 | 0.892 | 0.939 | 0.852–1.071 |

The median fell by a factor of 5.36 for this warm alternating workload.
The fixture has linear ancestry per branch and small record changes.
This does not measure a cold open, dense merge graphs or cache
replacement across more than two tips.

## Reused editor integration verification (2026-11-10)

Two Linux x86-64 debug builds ran serially on separate copies of the
same 100,000-record [structured fixture](#structured-integration-through-the-editor-2026-11-10).
Each build served the full sequence in one editor process. Both used the
same exact revisions, transaction IDs, edited value and operation limits.
Times include the pipe round trip and exclude process and fixture setup.

| Request | Before s | With reuse s |
|---|---:|---:|
| Start and retain the workspace | 14.340 | 14.246 |
| First conflict page | 6.941 | 6.820 |
| Repeat the same page | 6.874 | 0.081 |
| Record an edited choice | 6.806 | 0.113 |
| Finalize | 21.111 | 14.435 |
| First exact retry after finalization | 6.948 | 6.959 |
| Repeat the exact retry | 6.960 | 0.117 |

The parsed conflict, choice, finalization and retry responses matched
exactly, including both receipts. The fresh merge keeps native parent
closure verification. It clears the previous model opening, so the first
historical retry is cold. These are single debug observations on synthetic
records. Large-model and release latency require separate measurement.

## Structured integration through the editor (2026-11-10)

A Linux x86-64 debug build ran one integration over a copy of the
100,000-record synthetic fixture from the [CLI series](#structured-workflow-cli-integration-2026-11-09).
The two selected parents were already retained. A single persistent
editor process performed each request serially. Timings include the
pipe round trip and exclude fixture copying, reference setup and
process startup.

| Request | Wall time s |
|---|---:|
| Start and retain the workspace | 14.214 |
| List conflicts | 6.798 |
| Record an edited choice | 6.855 |
| Finalize | 21.225 |
| Retry the same finalization | 6.873 |

The fresh merge had the same model content as the previously verified
fixture result. The selected received reference and the exact retained
receipt remained available. The timings are single debug observations.
Repeated model opening remains part of conflict paging, choice and
finalization. Release editor latency and larger fixtures need separate
measurements.

## Detached SSH transfer and editor intake (2026-11-10)

A Linux x86-64 debug build used OpenSSH over loopback. The replicas
shared a 32 MiB opaque baseline and each had an independent one-byte edit.
The remote delta occupied 263,958 bytes in 13 chunks. After an injected
disconnect left two chunks in the cache, the source advanced again.
The detached transfer resumed the original manifest and fetched the
remaining 11 chunks in 4.575 seconds. The editor answered a branch
query while the download was running.

Native intake through the open editor process took 3.770 seconds.
The received revision exported to the exact source bytes, the working
branch retained its independent edit, and import replay inserted no
objects. This single observation separates transport from native
verification. Throughput and editor latency on large models, WAN
links and other platforms require separate qualification.

## Persistent editor branch reads (2026-11-10)

One Linux x86-64 debug build read the head of the same empty protected
repository through the CLI and through the [editor process](EDITOR-STDIO.md).
Each mode contributed 100 timed reads in two groups of 50, after five warmup
reads per group. The standalone measurement includes child startup and
repository opening. The persistent measurement starts after the ready frame
and includes the pipe round trip and JSON decoding.

| Mode | Median ms | p95 ms |
|---|---:|---:|
| One CLI process per read | 15.22 | 16.29 |
| Reused editor process | 1.10 | 1.30 |

This measures fixed branch-read overhead. Baseline verification, model
comparison and commits on large projects require separate measurements.

## Reused SSH watcher session (2026-11-10)

A Linux x86-64 debug build watched a 2 MiB opaque model over
OpenSSH and an isolated Paramiko loopback endpoint. Four idle
passes used the same project, recipient and one-second interval.

| Session policy | SSH connections | Wall time s |
|---|---:|---:|
| One round per connection | 4 | 4.431 |
| Four rounds per connection | 1 | 3.974 |

Both measurements include three seconds of configured waits.
A two-round limit used two connections for the same four passes.
A separate run received two distinct updates on one connection
after the source advanced. After an injected disconnect following
a partial round, the next session resumed the exact manifest.
The final export matched the source bytes and the local branch
retained its independent edit. These are single loopback
observations and include process and repository opening costs.

## SSH watcher with one cache slot (2026-11-10)

A Linux x86-64 debug build watched a 2 MiB opaque model over
OpenSSH on loopback with `--retire-completed` and a one-transfer
cache limit. It received two successive updates, retired each
after native verification, and finished on an idle observation.
The retirements removed 527,088 and 526,752 bytes. These totals
include both assembled artifacts and transport chunks.

Three passes took 5.378 s, including SSH connections, a source
write, native verification, cache maintenance and configured
delays. A separate replay used a synthetic pending marker at
the end of removal. The original physical replica completed
the checkpoint. A second physical replica with the same history
was refused. This is a single loopback observation.

## SSH watcher retry and local contention (2026-11-10)

A Linux x86-64 debug build watched a LocalDraft branch through
OpenSSH and an isolated Paramiko loopback endpoint. The fixture
started with an 8 MiB opaque model and divergent local work.
The first two connections closed before SSH negotiation completed.
A later session was interrupted after one complete payload chunk.
The source advanced before the next connection.

The watcher resumed the exact cached delta and downloaded eight
missing payload chunks. A held local repository lock blocked
import. After lock release, the watcher imported from the
completed cache without another SSH connection. It then received
the newer source revision and finished on an idle observation.
The target's working branch stayed at its independent revision.

Seven passes took 22.663 s, including nine seconds of configured
delays, injected failures, a source write and native verification.
The delays were 1, 2, 2, 2, 1 and 1 seconds. This is one fault and
recovery observation on loopback.

## SSH branch synchronization with retained bases (2026-11-10)

A Linux x86-64 debug build synchronized a LocalDraft branch through
OpenSSH and an isolated Paramiko loopback endpoint. The initial
opaque model contained 8 MiB of deterministic data. Each side
edited a different part of the model. Subsequent source revisions
each changed a different block.

| Operation | Elapsed s | Result |
|---|---:|---|
| Check an already retained source tip | 0.686 | Observation only, no staged artifact or cache creation |
| Resume the second update and import it | 3.114 | Seven missing chunks, exact older revision retained |

The second delta occupied 263,354 bytes. It used the first received
revision as its base. The next sync used the second received revision,
while the local working head stayed at its independent edit. Export
from the latest received revision reproduced the source file exactly.
The idle endpoint was given a missing staging directory to verify that
it completed without archive generation.

These are single loopback wall-clock observations. Both include
connection setup. The resume figure includes source regeneration,
cache verification and native import.

## Complete SSH replica after interruption (2026-11-10)

A Linux x86-64 debug build cloned a published LocalDraft checkpoint
through OpenSSH 10.2p1 and an isolated Paramiko 4.0.0 loopback
endpoint. The fixture had two branches and an 8 MiB opaque model.
Its complete backup occupied 8,660,672 bytes in nine blocks.

The first connection was cut after one complete block and one byte
of the next. The source project advanced before the retry. Clone
downloaded the eight missing blocks and verified and restored the
original checkpoint in 6.638 s. Both branch heads matched the
published checkpoint. After the served files were removed, offline
restore produced another repository whose exported backup matched
the original file byte for byte.

This single loopback wall-clock observation includes SSH setup,
cache validation and writes, assembly and native restore. It
does not isolate network throughput or qualify large-model WAN
deployments. The backup file SHA-256 was
`a90df367fa3e8e863347531ece83163ec51a42f373c59bdd39ffe8c042e3f949`.

## Negotiated SSH delta after source advance (2026-11-10)

A Linux x86-64 debug build negotiated a delta over OpenSSH
10.2p1 against an isolated Paramiko 4.0.0 loopback endpoint.
The shared opaque file base contained 32 MiB of deterministic
pseudorandom data. The source and recipient each changed a byte
in different blocks. The canonical delta was 263,958 bytes in
13 chunks and matched the separately exported delta checksum.

The first connection retained two chunks before truncation.
The source then added another revision. An exact retry regenerated
the older delta and fetched 11 missing chunks in 5.576 s. A
subsequent exact retry fetched zero. The recipient imported the
older revision as a separate reference and exported byte-identical
data while preserving its own main branch. The endpoint refused
an exact head from a private branch.

This single local wall-clock observation includes SSH setup,
closure verification, temporary delta generation, manifest
construction and cache writes. It does not measure WAN latency
or isolate network throughput. The exported delta SHA-256 was
`82d0a950102eaafab52959daa019ba47b34fe99b0f7ac3add47fc9acf03fe6ea`.

## Resumed SSH delta on loopback (2026-11-10)

A Linux x86-64 debug build using Rust 1.99.0 fetched a prepared
delta through OpenSSH 10.2p1 and an isolated Paramiko 4.0.0
test endpoint. The recipient already held the 8 MiB opaque
file's base. The delta occupied 263,481 bytes and contained
ten transfer chunks. The endpoint cut the first connection
after one complete chunk and one byte of the next. The next
invocation fetched the nine missing chunks in 0.311 s.
A subsequent retry fetched zero chunks. Import and export
reproduced the source revision's exact file bytes and preserved
the target's divergent main branch.

This is one local wall-clock observation including connection setup
and cache writes. It represents loopback with a prebuilt delta.
The artifact file SHA-256 was
`b54f335e2671cb074230e49ec6836be4d23a25744c40169dc155c92386cae22a`.

## Reference-event delta from a multi-branch offer (2026-11-10)

A Linux x86-64 release probe with Rust 1.99.0 reused the
[two-branch fixture](#reference-event-delta-with-two-shared-branches-2026-11-10)
on an Intel Core i9-9880H. The recipient added an independent edit
and offered four revisions from two branches. The sender skipped
the independent edit and dropped the shared ancestor already
covered by the two selected bases.

| Operation | Elapsed s |
|---|---:|
| Create a two-branch recipient offer | 0.000114 |
| Export with two explicit bases | 1.657444 |
| Select the two bases and export | 1.521904 |

Both exports produced the same 5,643 bytes. Import verified the
event and preserved the recipient's independent branch head.
These are single local wall-clock observations with uncontrolled
caches and host load. The export figures include verification and
staging, so their difference does not isolate base selection.

The probe executable SHA-256 was
`8f32b7343dbb0a2e5f071826d37e696687f58d1696bca486ed71a215faa61ef2`.
The artifact checksum was
`e5595654b759f2da088e7fc40b755d4ebc1cb9807bf07027a6f81b9c4b39cf13`.

## Resumable reference event with two local bases (2026-11-10)

A Linux x86-64 release probe with Rust 1.99.0 reused the
[two-branch event fixture](#reference-event-delta-with-two-shared-branches-2026-11-10)
on an Intel Core i9-9880H. The thin artifact was 5,643 bytes
and its manifest was 2,648 bytes. The receiver retained two of
31 frames, closed the cache owner and reopened it to receive
the remaining 29. The wire byte limit was 16 KiB.

| Operation | Elapsed s |
|---|---:|
| Inventory and encode the manifest | 0.000137 |
| Open cache and retain the first two frames | 0.007252 |
| Reopen cache and retain the remaining frames | 0.043684 |
| Reconstruct, verify and import | 1.450079 |

The receiver imported after the original artifact was removed.
The complete verified capsule was 33,584,039 bytes. Its identity
matched the export commitment, the event and completion verified
locally, and the target retained its original branch head. These
are single local wall-clock measurements with uncontrolled caches
and host load.

The probe executable SHA-256 was
`9cc332d968227a5b8065052aef4261d7d1f7624f570c2ffedc45abad62e582c9`.
The thin artifact checksum was
`e5595654b759f2da088e7fc40b755d4ebc1cb9807bf07027a6f81b9c4b39cf13`.

## Reference-event delta with two shared branches (2026-11-10)

A Linux x86-64 release probe with Rust 1.99.0 ran the legacy
published-rebase fixture on an Intel Core i9-9880H. Both model
branches shared a 16 MiB predecessor. The onto branch added a
distinct 16 MiB. The target held both branch revisions before
receiving the event. Each timing is one wall-clock observation
on local storage after setup.

| Operation | Elapsed s | Artifact bytes | Transmitted objects |
|---|---:|---:|---:|
| Export with the original revision as one base | 1.676 | 16,794,597 | 157 |
| Export with the original and onto revisions as bases | 1.562 | 5,643 | 24 |
| Reconstruct and import with two bases | 1.594 | 5,643 | 24 |

Both artifacts committed to the same complete capsule. Import
verified the event and its workspace completion, and the target
kept its branch head. A retry through the single-base artifact
inserted no objects or receipts. The size change reflects omitting
the onto branch's already available objects. Timings include
complete verification and use uncontrolled caches and host load.

The probe executable SHA-256 was
`102978e4dbbb7818ed35c3de2be7076be9af0ac67dc6f2186ac34c8b6e6d7192`.
The multiple-base artifact checksum was
`e5595654b759f2da088e7fc40b755d4ebc1cb9807bf07027a6f81b9c4b39cf13`.

## Reference-event base selection from a recipient offer (2026-11-10)

A Linux x86-64 release probe with Rust 1.99.0 reused the
[32 MiB event boundary](#reference-event-delta-over-a-32-mib-shared-base-2026-11-10)
on an Intel Core i9-9880H. The recipient had one additional
independent edit. Its two-revision offer listed that edit first
and the shared boundary second. Each timing is one wall-clock
observation on the same fixture after setup.

| Operation | Elapsed s |
|---|---:|
| Create recipient offer | 0.000094 |
| Export with explicit base | 1.613 |
| Export with recipient offer | 1.512 |
| Refuse an offer listing only the independent edit | 0.141 |

Both successful exports produced the same 6,641 bytes. Import
reconstructed the same complete capsule, verified the event and
preserved the recipient's edited branch. The unmatched offer left
no output. The probes ran serially with uncontrolled caches and
host load. These measurements cover local artifact preparation.
The successful export times include complete capsule staging
and verification.

The probe executable SHA-256 was
`7443ffaaecef72490ff67bf28953f02a36064f6561654d5145eb97a38e052ec0`.
The artifact checksum was
`163042c2e156e5cea08e10d0a62f6776d38604d98323321e1305f73775e721e7`.

## Reference-event delta over a 32 MiB shared base (2026-11-10)

A Linux x86-64 release probe with Rust 1.99.0 used the legacy
published-rebase fixture on an Intel Core i9-9880H. Its model
boundary contained 128 unchanged 256 KiB values. The recipient
already held that boundary. The probe timed each operation once
on the same fixture after setup.

| Operation | Elapsed s | Artifact bytes | Transmitted objects |
|---|---:|---:|---:|
| Export the complete capsule | 1.407 | 33,583,147 | 290 |
| Export the thin event artifact | 1.550 | 6,641 | 31 |
| Reconstruct and import the thin artifact | 1.393 | 6,641 | 31 |

The complete capsule contained six model receipts and the thin
artifact contained five. The recipient reconstructed the identical
complete capsule, inserted 31 objects, and verified the event and
its workspace completion. Reimport through the complete form
inserted no objects or receipts and kept the same branch head.
The thin form saves transfer bytes while the source still stages
the complete capsule and the recipient verifies the complete
selected closure. These single observations use local storage
and uncontrolled filesystem caches and host load.

The probe executable SHA-256 was
`d768d438a9b464ca126825d67963321b851cc3156ee7160de7e31106e9c6ca65`.
The thin checksum was
`163042c2e156e5cea08e10d0a62f6776d38604d98323321e1305f73775e721e7`.

## Selected reference-event capsule (2026-11-10)

A Linux x86-64 release probe with Rust 1.99.0 used the legacy
published-rebase fixture on an Intel Core i9-9880H. The source also
held an unrelated branch with 128 distinct 256 KiB values, totaling
32 MiB. The recipient had the event's model boundary. Each duration
is one local wall-clock observation measured after setup.

| Operation | Elapsed ms | Artifact bytes |
|---|---:|---:|
| Export and verify the event capsule | 42.932 | 6,355 |
| Export the complete native backup | 359.384 | 33,583,468 |
| Verify and import the event capsule | 39.775 | 6,355 |
| Repeat the exact capsule import | 32.246 | 6,355 |

The capsule contains 30 objects and six model receipts. The initial
import inserted 27 objects. The target verified the event and its
workspace completion, preserved its branch and excluded the unrelated
revision. The retry inserted no objects or receipts. The backup
contains 290 objects and represents the entire source. The size and
time differences reflect those scopes. The measurements cover a
single event with a small dependency closure, with uncontrolled
filesystem caches and host load.

The probe executable SHA-256 was
`6735198dc6f12aee4863489fa033b12a95d9b28f1554f8e51d10a3f41d443ec6`.
The capsule checksum was
`63ba834fae5a69b4761e890b9ea743e61302f09419ccb93d157fee3a9ade6077`.

## Portable delta base offer (2026-11-10)

Two Linux x86-64 release builds used Rust 1.99.0 and the
[256 MiB opaque fixture](#disk-staged-opaque-file-save-2026-11-10)
on an Intel Core i9-9880H. The receiving replica held the base.
The sender had one additional revision editing one block. The
152-byte recipient offer listed the base, and the sender found it
after checking two revision envelopes.

| Operation | Previous build s | Current build s | Current peak RSS KiB |
|---|---:|---:|---:|
| Create one-revision recipient offer | — | <0.01 | 11,480 |
| Export one-block delta, explicit base previously and offer now | 2.78 | 2.91 | 542,128 |
| Export an empty delta, explicit base previously and offer now | 2.71 | 1.53 | 542,432 |

The previous and current executables produced byte-identical 265,548-byte
deltas for the edit. With an offer containing the exact source head,
the current executable visited one revision envelope, verified the
selected closure once, and produced the same 122-byte empty delta
as the previous build. These are individual whole-process GNU time
samples with uncontrolled host load and filesystem caches. The results
cover a short synthetic history and local storage. The edited-case
timings include repository opening and full closure checks.

Executable SHA-256 values were
`64cfbb7fc85b05079c2efc835cbdc39186db3945e985af8aa0b8b7f57ec12dc7`
for the previous build and
`7c14f7612c3e3b7dccbefadf7e120d40e82259c55e48cecfcb6217e55ccbaea6`
for the current build.

## Resumable delta over a 256 MiB base (2026-11-10)

A Linux x86-64 release build with Rust 1.99.0 ran against two
independently created replicas on an Intel Core i9-9880H. Both
replicas retained the 256 MiB base from the [opaque file
fixture](#disk-staged-opaque-file-save-2026-11-10). Only the source
received the one-block edit. The delta contained 21 native objects
in 265,548 bytes. Its manifest occupied 1,992 bytes. Together they
used 267,540 bytes, about 0.10% of the original artifact size. The
receiver retained two frames in one process and the remaining 21
in a second. The transfer commands used a 1 MiB wire limit and a
120-second deadline.

| Operation | Elapsed s | Peak RSS KiB | User CPU s | System CPU s |
|---|---:|---:|---:|---:|
| Export delta | 2.95 | 541,892 | 2.54 | 0.28 |
| Prepare manifest | <0.01 | 9,720 | 0.00 | 0.00 |
| Receive first two frames | 0.01 | 9,544 | 0.00 | 0.00 |
| Resume remaining frames | 0.05 | 9,480 | 0.00 | 0.00 |
| Verify and import | 2.78 | 543,620 | 2.47 | 0.25 |
| Retry import | 2.75 | 543,484 | 2.47 | 0.25 |

The target imported after removal of the source artifact and manifest.
Its active branch remained at the base, and a restore from the
received revision matched the edited input byte for byte. The retry
inserted no new objects and created no reference. The timings are
single serial GNU time samples on local storage with uncontrolled
filesystem caches and host load. Export and import still verify
selected closures, including the base. The sample measures one
synthetic artifact edit, not network throughput, initial replication
or a native building model.

The executable SHA-256 was
`64cfbb7fc85b05079c2efc835cbdc39186db3945e985af8aa0b8b7f57ec12dc7`.
The portable delta checksum was
`c81ec701d9eb2a6fb0b86522722842ed61adaa0ded8fac0f9cda1fcf3c883051`.

## Disk-staged opaque file save (2026-11-10)

A Linux x86-64 release build with Rust 1.99.0 ran five commands
serially against a fresh local repository on an Intel Core i9-9880H
host. The input contained 1,024 pseudo-random 256 KiB blocks generated
with Python `random.Random(0).randbytes`. The update overwrote the first
16 bytes of block 512. Each row is a single whole-process observation
from GNU time, including repository open. Save and update also include
the durable commit. Host load and filesystem caches were uncontrolled.

| Operation on the 256 MiB file | Elapsed s | Peak RSS KiB | User CPU s | System CPU s |
|---|---:|---:|---:|---:|
| First save | 18.92 | 544,228 | 15.37 | 1.38 |
| Update one block | 11.22 | 543,184 | 10.40 | 0.62 |
| Exact update retry | 15.41 | 542,504 | 14.45 | 0.60 |
| Compare the two revisions | 16.10 | 542,124 | 15.44 | 0.51 |
| Restore the updated revision | 6.02 | 541,636 | 5.39 | 0.46 |

The retry returned the update revision, the comparison identified
exactly one changed block at offset 134,217,728, and the restored
file matched the updated input byte for byte. Disk staging bounds the
application's payload buffers. The roughly 529–531 MiB process
peaks include native storage and file mappings. This single sample
covers local opaque history on Linux. Transfer, cold-cache performance,
and peak memory on other platforms need separate measurements.

The measured executable SHA-256 was
`a85a9bbe548de6088fae900c9f85d841b445f9976dae72540e50d17b84a149de`.
The original and updated input SHA-256 values were
`cf5dfe1bad857a672cc75924fb7c101f5797ea83f7e26e84aac68955230c4802` and
`276ab63aa1655b1409d392dfa78bfeaecb69a715b4a07295044dcb2fee320912`.

## Selected merge-parent verification scratch (2026-11-10)

The [raw comparison report](benchmarks/selected-merge-parent-verification-scratch-2026-11-10.json)
records release probes built from signed source `3e1e80d` and
`d227438`. Each pair used one local copy of a previously
verified [W-01 Integration fixture](#structured-workflow-cli-integration-2026-11-09),
the same ordered model parents and identical explicit limits. The probe
timed `Repository::prepare_merge_parents`, including its revision graph
and selected object closure, after native repository open.

Each entry is one serial observation. Binary order alternated by size.
Filesystem caches were shared and host load was uncontrolled. The raw
report records process CPU, faults, filesystem operations and peak RSS
alongside the probe's elapsed time. The filesystem counts are per-process
GNU time observations.

| Model records | Verified objects | Baseline s | Optimized s | Baseline / optimized |
|---:|---:|---:|---:|---:|
| 100,000 | 200,146 | 1.646 | 1.120 | 1.47× |
| 500,000 | 1,000,147 | 11.341 | 8.927 | 1.27× |
| 1,000,000 | 2,000,176 | 23.872 | 23.675 | 1.01× |
| 10,000,000 | 20,000,198 | 468.038 | 488.091 | 0.96× |

The complete graph and closure reports matched at every size. The
storage witness and database length stayed unchanged after each probe.
Native repository open updated the database timestamp on the local
copies. At 10M, GNU time reported 48,440,616 filesystem
outputs for the baseline and 29,996,880 for the optimized
build. Peak process RSS was 1127.7 and 1124.8 MiB,
respectively. Process CPU time fell from 433.60 to 384.71 seconds
while elapsed time rose from 468.038 to 488.091 seconds. Host and
cache conditions varied during the serial comparison.

These measurements cover synthetic selected-parent preparation. Fresh
workflow finalization, full-repository verification, real models and
repeatability on an idle host require separate measurements.

## Shared structured workflow opening (2026-11-09)

The [raw comparison report](benchmarks/structured-workflow-cli-shared-opening-2026-11-09.json)
records release builds from signed source `f000dec`
and `7c8459d`. Both binaries ran against the
same repositories and immutable checkpoints from the earlier
[W-01 Integration series](#structured-workflow-cli-integration-2026-11-09).
The comparison covers listing conflicts and retrying a finish that had
already committed. The input is a synthetic structured projection with
32-byte values and six affected addresses.

Each table entry is one elapsed observation from a separate CLI process,
using the same explicit limits for both builds. The binary order
alternated by size and was reversed for finish retries. Processes ran
serially with shared filesystem caches and uncontrolled host load. The
ratios compare this paired run. The raw report also records process CPU
time, page faults, host load and peak RSS.

| Records | Conflicts before s | Conflicts after s | Ratio | Finish retry before s | Finish retry after s | Ratio |
|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.714 | 0.567 | 3.02× | 1.639 | 0.617 | 2.66× |
| 500,000 | 9.281 | 3.328 | 2.79× | 10.347 | 5.227 | 1.98× |
| 1,000,000 | 21.548 | 6.411 | 3.36× | 20.174 | 6.726 | 3.00× |
| 10,000,000 | 427.288 | 96.437 | 4.43× | 345.005 | 99.456 | 3.47× |

Across all four sizes, complete parsed conflict outputs and both retained
receipts matched the earlier results. The storage witness stayed
unchanged after each command. At 10M, peak CLI RSS went from
1080.1 to 1083.8 MiB for conflicts and from
1080.3 to 1084.6 MiB for the retry.

In the separate default-limit probe, the optimized conflict listing
accepted 100k records. The baseline reached the adapter work ceiling at
100k, and both builds reached it at 500k, 1M and 10M. The comparison
covers previously committed local Integration on synthetic records.
Fresh finalization still includes a complete model closure check.
Large-model LinearReplay, semantic validation, real heterogeneous
models and repeatable idle-host timings require separate qualification.

## Structured workflow CLI integration (2026-11-09)

The [raw W-01 CLI report](benchmarks/structured-workflow-cli-2026-11-09.json)
records signed source `f000dec32d026d10613c2fef51e3a9eeee57b5ec`, 328
unchanged Rust/Cargo/fixture inputs and release CLI SHA-256
`ad144959f67ca298f4119641215f386f2dbf4048cf3b31f3c9de30c43cb59ef3`.
Each of four Linux runs used a separate copy of the corresponding
[previously verified synthetic repository](benchmarks/generic-record-merge-contended-2026-10-29.json).
Physical copying and fixture preparation were timed separately. Initial
import belongs to that earlier series. A new target alias selected the
original two parent revisions. The workflow affected six addresses,
resolved one edited conflict and produced five record changes. The
32-byte synthetic values exercise a namespaced structured projection.

One release process ran per phase, serially, on the same host with shared
filesystem caches. The raw report records host load at each phase,
process CPU time, page faults and peak RSS. These are single observations
under uncontrolled host load. The prior verified merge already supplied
the identical result tree, so the final writer reused its content-addressed
records and nodes. Each case produced a distinct model revision and
workspace transition. This fixture measures the CLI openings, guards and
closure checks with a deduplicated result.

| Records | Start s | Conflicts s | Resolve s | Finish s | Exact retry s | Terminal status ms | Peak CLI RSS MiB |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.301 | 1.545 | 1.603 | 2.798 | 1.603 | 6.342 | 54.0 |
| 500,000 | 8.609 | 8.410 | 8.555 | 17.461 | 8.600 | 7.484 | 199.0 |
| 1,000,000 | 33.463 | 19.979 | 23.658 | 67.292 | 26.150 | 6.287 | 380.8 |
| 10,000,000 | 529.452 | 399.321 | 315.142 | 655.965 | 319.119 | 12.575 | 1129.1 |

The CLI defaults refused the conflict listing at the adapter work ceiling
in all four cases, before a write. The successful series used the explicit
per-size allowances in the raw report. A separate 100k pilot with a
300,016-record cumulative allowance refused at finalization and preserved
the exact model and workspace heads.

Each completed case preserved both ordered model parents and all expected
raw addresses and bytes. The literal check confirmed the deletion, the
addition and the present empty value. The exact retry retained both original
receipts without changing the storage witness. The independent literal
10M record check took 136.313 seconds and complete repository verification
took 324.149 seconds, both outside the CLI table. Peak CLI RSS excludes
the separate fixture preparation and oracle processes.

Conflict listing, saving a choice and exact finish retry each reopen and
check the three selected models. Start verifies their selected history
and fresh finish adds the complete parent proof. At 10M, these phases
take minutes even though the selected delta has five changed records.
Terminal status verifies the retained workspace and receipt bindings
within a different proof scope. The CLI observations cover short-history
local Integration on synthetic data. Large-model LinearReplay,
heterogeneous models, geometry, semantic validation and repeatable
idle-host performance remain separate qualification work.

## Generic structured-record merge under concurrent host builds (2026-10-29)

The [raw generic record report](benchmarks/generic-record-merge-contended-2026-10-29.json) records signed producer `4622fa6e4f1345f09d9abf48427bd4832a722808`, 302 fixed Rust/Cargo/compatibility inputs and executable `1a7d52cda23d0d33ee3496f72e7adf3f1e08560b49705d3619d6420cbfc3a24f`. Four release processes ran serially in fresh repositories at 100k, 500k, 1M and 10M synthetic namespaced records. One immutable source snapshot and copied executable were verified throughout. All four cases passed complete independent raw-address/byte oracles, actual ordered model-parent and literal completion checks, exact retry without a storage-generation change, lease release and complete repository verification.

**Host condition: multiple concurrent builds were reported during this series. Their exact overlap with each case is unknown, so the entire series is conservatively classified as contended observations and functional qualification under load, not isolated performance qualification.** The agent launched no concurrent heavy build/test during the native cases. Times are single observations, not percentiles or an idle-host scaling curve. They must not be normalized or compared with other runs as though host contention, caches and workload were controlled.

The host reports an Intel Core i9-9880H, 16 logical CPUs and 64,474,372 KiB physical memory; runtime affinity inherited CPUs 0–15. Default independent-value hashing stayed serial. The fixture has 32-byte nonempty raw values, one declared reusable lineage and no geometry, large resources, references or semantic validation. Two branches affect six addresses; one explicit edited conflict yields five actual changes, including deletion, addition and a present empty value. The main measurements use explicitly raised model/import/maintenance limits, with a fixed two-MiB/four-lease pending allowance. This is the existing ordinary LocalDraft merge/followup facade, **not** the accepted W-01 persistent generic workflow or a shared authenticated integration.

### Observed operation phases

Three complete openings sum the ours session, base snapshot and alternate snapshot within a process already warmed by fixture construction and its independent base oracle. Sparse-plan and candidate columns cover preparation, not the full user operation. Publication includes complete selected-parent closure proof and atomic model/completion storage. No phase quantiles or phase sum is a user-operation percentile.

| Records | Three full openings s | Sparse plan ms | Explicit candidate ms | Publication incl. full parent proof s | Exact retry ms | Whole-process peak RSS MiB |
|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.549672 | 5.599674 | 2.991757 | 1.165334 | 2.291483 | 104.30 |
| 500,000 | 8.102346 | 5.630798 | 2.713959 | 7.862349 | 1.961820 | 475.08 |
| 1,000,000 | 18.130960 | 6.783897 | 2.874132 | 19.974672 | 2.277872 | 937.93 |
| 10,000,000 | 390.274578 | 8.027686 | 2.888517 | 305.911231 | 2.565509 | 6239.59 |

### Complete process and default-operation probe

| Records | Process elapsed s | Peak RSS MiB | Default operation limits, raised repository writer limits |
|---:|---:|---:|---|
| 100,000 | 7.006 | 104.30 | accepted |
| 500,000 | 38.371 | 475.08 | refused: adapter work |
| 1,000,000 | 87.685 | 937.93 | refused: adapter work |
| 10,000,000 | 1503.250 | 6239.59 | refused: adapter work |

The process includes repository/fixture creation, all staged timings, independent complete base/result oracles, the default-operation probe, complete verification and teardown. It is not one merge latency. Peak RSS includes this process's fixture/import, storage caches and oracle buffers, excludes other builds, and is not steady editing memory; contention can affect residency. Stage timings exclude some setup/teardown and the default-operation probe and therefore do not sum to process elapsed.

The default-operation probe accepts the 100k result and refuses 500k/1M/10M at the existing 50-million-work-unit cap, after about 171k decoded records. Repository writer limits remain raised in that probe, so it does not establish untouched-default import or deployment capacity. The raw report retains each exact counter, bound, phase and refusal.

### Findings and limits

For this six-address fixture, the plan retains 2,154 logical bytes and the final pair 3,476 bytes in two shared leases at every size. These are retained preparation allowances, not process RSS. Sparse planning/candidate preparation observes only the affected paths/records; complete endpoint opening, selected-parent verification and full integrity checks remain substantial whole-model/history work. The observed 10M publication is 305.911231 seconds and the three openings total 390.274578 seconds under the reported contention; this is not evidence of interactive end-to-end 10M merge latency.

The useful result is exact preservation and bounded sparse preparation through 10M synthetic records under the observed load. The remaining performance issue is the complete validation/publication path, rather than the fixed five-record candidate alone. Reducing repeated whole-history work requires separately qualified private evidence reuse or another proved optimization; integrity, full replicas, exact retries and explicit validation absence cannot simply be removed. This series does not isolate the contribution of CPU contention, cache thresholds, allocation or storage access, and proves no universal timing growth law.

Real heterogeneous models, large payloads, complete dependencies, long histories, multi-client synchronization, geometry/editor integration, other-platform runtimes and physical power loss remain outside this fixture. `semantically_validated` stays false and references remain NotInspected. Repeatable idle-host performance qualification requires a separately controlled run. Existing historical benchmark artifacts are retained unchanged; this report adds a new workload rather than rewriting old measurements.

## Explicit multiple-parent native integration (2026-10-23)

The [DAG integration report](benchmarks/dag-integration-2026-10-23.json) records signed implementation `b152287b25727aef56f4ab6fe8f4fd5b73826f02`, `150` unchanged Rust/Cargo input hashes and executable `521eb3d109ff2b106255a16e55eba38010d637b710dc845c57e9b7640bffb1d6`. One serial local process per size uses N synthetic clean-saved native Element rows plus eight metadata/Type/View/Blob/Family rows. One opaque one-MiB Blob remains unchanged. This workload selects native capability family v5 and integration workspace profile 3, with unchanged native codec 2 and adapter projection 1.

A separately timed explicit migration fully verifies the retained initial repository and enables DAG capability without changing the preexisting revision/root identity. Three complete base validations then establish the reusable workflow facade and two native sessions that publish divergent branches. Two whole-record conflicts involve an Element and the document header; other changes include an independent edit on each side, an Element-to-Type move, opaque metadata and a Family value. The completed result retains actual ordered model parents `[ours, theirs]`; the four typed workspace revisions remain linear.

### Repeated complete bounded inspections

The same facade performs 101 active/unresolved inspections, retains two explicit choices, and performs 101 resolved inspections. Each mode includes its first call and all raw observations. These are repeated inspections of the same immutable endpoint/workspace state within a mode, not 202 different edits. Timers include bounded endpoint production and typed ancestry/history auditing, plus candidate validation when resolved. They exclude migration, earlier complete base opening, finalization and later full oracles. Do not add phase quantiles into a user-operation percentile.

| Initial Elements | State | First ms | p50 ms | p95 ms | p99 ms | Maximum ms |
|---:|---|---:|---:|---:|---:|---:|
| 100,000 | Active | 11.732 | 10.495 | 11.807 | 15.401 | 16.321 |
| 100,000 | Resolved | 11.898 | 12.049 | 13.411 | 13.895 | 15.016 |
| 500,000 | Active | 12.105 | 12.628 | 15.904 | 18.120 | 21.492 |
| 500,000 | Resolved | 13.258 | 14.350 | 16.745 | 17.969 | 18.147 |
| 1,000,000 | Active | 12.893 | 13.879 | 16.285 | 17.185 | 17.267 |
| 1,000,000 | Resolved | 15.687 | 14.742 | 16.530 | 17.173 | 17.570 |
| 10,000,000 | Active | 18.588 | 15.208 | 21.986 | 22.746 | 23.771 |
| 10,000,000 | Resolved | 17.449 | 16.284 | 18.061 | 19.562 | 19.705 |

The following completed work counters repeat within each mode. Structural fetches add the two endpoint producers. Every original per-endpoint read/byte/skip/work/depth counter remains in the report.

| Initial Elements | State | Preview structural node fetches | Preview point probes | Preview envelope bytes | Preview staging charge | Logical keys | History/ancestry visits | Typed history bytes |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | Active | 346 | 93 | 1,927 | 28,738 | 7 | 5 | 460 |
| 100,000 | Resolved | 346 | 93 | 1,927 | 28,738 | 7 | 7 | 2,750 |
| 500,000 | Active | 418 | 93 | 1,927 | 28,738 | 7 | 5 | 460 |
| 500,000 | Resolved | 418 | 93 | 1,927 | 28,738 | 7 | 7 | 2,750 |
| 1,000,000 | Active | 476 | 93 | 1,927 | 28,738 | 7 | 5 | 460 |
| 1,000,000 | Resolved | 476 | 93 | 1,927 | 28,738 | 7 | 7 | 2,750 |
| 10,000,000 | Active | 544 | 93 | 1,927 | 28,738 | 7 | 5 | 460 |
| 10,000,000 | Resolved | 544 | 93 | 1,927 | 28,738 | 7 | 7 | 2,750 |

`preview_work` excludes typed workspace history, ancestry, candidate construction, commit work, storage-health operations and the tree paths underlying point probes. `audit_steps` counts endpoint ancestry plus workspace revision visits, and `audit_bytes` counts returned typed history payload bytes. These counters do not add up to total CPU, physical I/O or process allocation. No inner parent-closure counters are inferred from them.

### Complete scans, migration and process memory

| Initial Elements | Full import s | Explicit migration s | Facade base opening s | Ours base opening s | Theirs base opening s | Cold convenience retry s | Whole-process peak RSS KiB |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.324 | 1.186 | 0.390 | 0.390 | 0.388 | 0.434 | 137,844 |
| 500,000 | 7.080 | 8.108 | 2.287 | 2.346 | 2.547 | 2.383 | 607,580 |
| 1,000,000 | 14.612 | 18.126 | 5.073 | 5.067 | 5.075 | 5.007 | 1,193,580 |
| 10,000,000 | 183.594 | 266.861 | 114.015 | 114.169 | 116.490 | 83.704 | 9,646,400 |

Migration includes a complete retained-content inspection and its guarded format publication. It is not a constant-time metadata-only operation. There are three complete baseline openings before inspection samples; the later cold convenience finalize retry performs a fourth after reopening the repository in the same process. This is a fresh handle/facade, not cold filesystem or device caches. Separate ordinary CLI invocations also repeat complete baseline opening.

GNU peak RSS covers the whole process: fixture/import, migration and parent-proof scratch/cache use, all complete baseline scans, bounded workflow work, four materialized selected snapshots, full-planner structures, an independently reconstructed complete result, oracles and cleanup. It is not isolated preview memory, a facade allocation result or a logical-budget-to-RSS conversion. The public facade has no measured pending-occupancy gauge; only setup native-session leases are checked exactly for release.

### Fresh DAG finalization and retained outcomes

| Initial Elements | Workspace start ms | Two choices aggregate ms | Whole fresh DAG finalization s | Finalized inspection ms | Post-reopen ancestry checks ms |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 27.520 | 50.470 | 1.165 | 12.926 | 0.222 |
| 500,000 | 26.899 | 44.163 | 7.919 | 15.299 | 0.286 |
| 1,000,000 | 32.903 | 46.902 | 17.084 | 15.622 | 0.216 |
| 10,000,000 | 31.036 | 65.201 | 274.566 | 19.824 | 0.218 |

`dag_finalize_ms` measures the actual fresh facade finalization call, including typed history/candidate work, its complete selected-parent graph/model-closure proof, and the guarded atomic merge-plus-linear-completion pair. It is **not** an isolated native transaction or atomic-pair-only timer. The workload does not perform a duplicate diagnostic parent proof, expose separate inner-proof timing/counters or infer them by subtraction. Complete selected-parent closure can scale with retained parent history and model content even when the resolved delta is small.

A later independent projected metadata publication advances the model head. Exact original start, resolution, finalization and setup-model retries return their original retained identities without rewinding that later head or changing the witness; a cold convenience finalization retry retains the same result. Five model plus four workspace revisions are retained. Eight parent edges, workspace genesis and the initial model genesis are checked after reopening. Independent graph queries confirm that both source revisions are ancestors of the result and that the alternate parent remains an ancestor of the later model head. These selected checks are not complete retained-graph verification.

### Complete native and planner oracles at every size

| Initial Elements | Initial load s | Ours load s | Theirs load s | Final load s | Full three-way plan s | Full resolved-snapshot oracle s |
|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 0.415 | 0.422 | 0.422 | 0.420 | 0.246 | 0.293 |
| 500,000 | 2.603 | 2.662 | 2.588 | 2.575 | 1.371 | 1.683 |
| 1,000,000 | 5.782 | 5.875 | 5.771 | 5.773 | 2.724 | 3.370 |
| 10,000,000 | 122.832 | 128.800 | 129.449 | 126.853 | 32.461 | 38.756 |

At all four sizes, including 10M, complete initial/ours/theirs/final snapshots are checked against every generated key/value, row count, raw byte total and ordered digest. The complete legacy planner independently matches exact conflict alternatives/classes and automatic-change counts. Its complete resolved native snapshot must equal the DAG integration result. Revision identities, native snapshot commitments and profile-specific conflict IDs are distinct domains. The four generated-row/hash oracle durations remain separately recorded. These full checks run outside the inspection timers; none is omitted or sampled at the largest size.

The latest external metadata revision is point-checked, not a fifth full selected-state oracle. A complete final retained-graph maintenance pass, backup/restore and crash recovery are outside this harness. The migration and selected-parent closure checks have their separately stated scopes.

### Explicit benchmark-only budgets and limits

The raw report retains every configured allowance. The parent graph uses 1,000 revisions, 8,000 edges, 8 MiB encoded revision bytes, 1,000 pending tasks, 100,000 work units, 8 MiB logical scratch and a 3,600-second cooperative deadline. Complete parent-closure verification and explicit migration use `2*N + 10,000` model objects, 1,000 branches, 1,000 transactions, 2 MiB + 64 bytes per object, 16 GiB aggregate bytes, 8,000 revision edges and a 3,600-second maintenance deadline. Remaining per-stage scratch/resource/descriptor/shape allowances are recorded verbatim. These explicit library settings exceed some ordinary CLI defaults; success does not establish availability under the default CLI parent-proof limits.

Native/preview/candidate/history budgets are recorded separately. Maximum staging reservation and accepted logical staging charges are not total process memory. Allocator slack, parser scratch, native caches, structural paths, caller inputs and temporary disk have separate costs. Reported database file length is apparent metadata length, excluding guard/redo evidence, allocated-block accounting and transient files. No hard elapsed-time, disk-reservation or general capacity guarantee follows from the quotas.

This is one serial local clean-saved synthetic workload per size, with two fixed conflicts and a short history. It does not qualify arbitrary wide changes, deep or adversarial histories, real geometry, permanent identity, dependency/semantic integration, editor feeds/undo/overlays, signed merge authority, network/shared admission, CPU-parallel execution, platform/power-loss behavior or production stability. It provides no controlled causal timing comparison against earlier single-parent or other named measurements. Rebase and the complete collaboration specification remain unfinished.

## Reusable incremental native integration (2026-10-23)

The [incremental integration report](benchmarks/incremental-integration-2026-10-23.json) records implementation `aed34c893d48ac6b8fa2688cc986fcea1c18601a`, `137` unchanged build-input hashes and executable `05b84bfed80686b869fb08444f60314fc565e88727c69f97c98c8337eaaffc98`. One serial local process per size exercises N distinct clean saved Element records plus eight metadata/Type/View/Blob/Family rows. A one-MiB opaque Blob remains unchanged. Two bounded native batch publications produce divergent branches with two conflicts (one Element value and the header), an independent edit on each side, an Element-to-Type move, opaque metadata and a Family change.

The consumer facade completely validates its private base before those external publications. Two additional full native-session openings publish the branches. The reusable facade then performs 101 active/unresolved inspections, records two explicit choices, and performs 101 resolved inspections. Each mode includes its first call and retains every raw sample. The same exact endpoints and workspace state are reused within a mode; this does not simulate a stream of 202 different model edits.

### Actual reusable inspection calls

Timers include endpoint preview production, typed workspace/history auditing and resolved-candidate validation when applicable. They exclude the earlier full opening and later finalization/oracles. These are individual inspection quantiles, not end-to-end user-operation percentiles; do not add phase quantiles.

| Initial Elements | State | First ms | p50 ms | p95 ms | p99 ms | Maximum ms |
|---:|---|---:|---:|---:|---:|---:|
| 100,000 | Active | 10.901 | 9.940 | 11.694 | 12.647 | 15.274 |
| 100,000 | Resolved | 10.550 | 10.631 | 11.618 | 12.638 | 12.641 |
| 500,000 | Active | 12.068 | 10.928 | 12.100 | 12.450 | 15.303 |
| 500,000 | Resolved | 14.145 | 12.688 | 15.044 | 15.444 | 15.489 |
| 1,000,000 | Active | 14.198 | 11.434 | 13.435 | 14.198 | 14.598 |
| 1,000,000 | Resolved | 12.959 | 12.731 | 15.854 | 16.523 | 16.715 |
| 10,000,000 | Active | 14.967 | 12.584 | 15.152 | 15.386 | 16.671 |
| 10,000,000 | Resolved | 13.662 | 13.569 | 16.406 | 22.064 | 22.709 |

The following work values repeat within each mode's samples. Structural fetches add the two endpoint preview counters. The complete per-endpoint counters, byte/work/peak/skip/depth observations and all raw timing samples remain in the report.

| Initial Elements | State | Preview structural node fetches | Preview point probes | Preview envelope bytes | Preview staging charge | Logical keys | History/ancestry visits | Typed history bytes |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | Active | 346 | 93 | 1,927 | 28,738 | 7 | 5 | 460 |
| 100,000 | Resolved | 346 | 93 | 1,927 | 28,738 | 7 | 7 | 2,750 |
| 500,000 | Active | 418 | 93 | 1,927 | 28,738 | 7 | 5 | 460 |
| 500,000 | Resolved | 418 | 93 | 1,927 | 28,738 | 7 | 7 | 2,750 |
| 1,000,000 | Active | 476 | 93 | 1,927 | 28,738 | 7 | 5 | 460 |
| 1,000,000 | Resolved | 476 | 93 | 1,927 | 28,738 | 7 | 7 | 2,750 |
| 10,000,000 | Active | 544 | 93 | 1,927 | 28,738 | 7 | 5 | 460 |
| 10,000,000 | Resolved | 544 | 93 | 1,927 | 28,738 | 7 | 7 | 2,750 |

`preview_work` counts the two endpoint producers and logical-neighborhood assembly. It excludes workspace ancestry/history, candidate construction, exact transition replay internals, storage health checks and the tree paths underlying bounded point lookups. `audit_steps` counts endpoint ancestry plus workspace-revision visits; `audit_bytes` counts returned typed history point-read bytes. Neither adding these counters nor their timing phases creates a complete physical-I/O, CPU or allocation account. Repeated/absent probes and accepted envelope copies are charged according to their API contracts.

### Complete opening, actual publication and retry phases

| Initial Elements | Full import s | Facade base opening s | Ours base opening s | Theirs base opening s | Workspace start ms | Two choices aggregate ms | Atomic finalization ms | Cold convenience retry s | Whole-process peak RSS KiB |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.263 | 0.358 | 0.361 | 0.365 | 35.544 | 47.729 | 36.369 | 0.378 | 137,028 |
| 500,000 | 6.524 | 2.135 | 2.167 | 2.111 | 27.164 | 54.385 | 33.538 | 2.202 | 606,620 |
| 1,000,000 | 13.297 | 4.443 | 4.497 | 4.457 | 37.784 | 57.316 | 37.853 | 4.608 | 1,192,932 |
| 10,000,000 | 177.222 | 104.430 | 106.164 | 106.577 | 31.790 | 46.638 | 39.937 | 78.135 | 9,645,952 |

There are three complete baseline openings before the repeated inspections. The separately timed cold convenience finalize retry performs a fourth complete opening after reopening the repository in the same process. It is a new handle/facade context, not cold OS storage, and is distinct from repeated in-process facade calls. The ordinary CLI's separate invocations likewise use cold-open convenience APIs rather than preserving an in-process facade.

The report separately retains fixture creation, each setup batch's preparation and durable commit, final-state inspection, external publication, historical workflow retries, original model retry, repository reopening and seven retained parent-link checks. The two choices have one aggregate timer. Apparent database file length is not allocated disk blocks or whole-directory usage. Existing sources remain unchanged; historical report timings retain their named implementation/workload scope.

Finalization publishes the exact model delta and workspace completion atomically. A later independent native-metadata publication advances the model head. Original start/resolve/finalize requests and the original setup transaction then return their retained successful identities without rewinding that later head or changing the guarded witness. A cold finalize retry preserves the same result. The run retains five model revisions and four workspace revisions; the model result transaction is independently derived from the exact project/finalization transaction and checked against stored context/history.

### Independent complete native/result oracles

Every size, including 10M, loads all four selected states: initial, ours, theirs and finalized integration result. Each complete map is checked against every generated typed key/value, expected count, aggregate bytes and ordered hash. The original complete planner independently matches conflict classes and exact alternatives; its complete resolved snapshot must equal the final native snapshot. Profile-specific plan/conflict IDs intentionally differ. These oracles are outside the 202 inspection timers and are neither sampled nor omitted at the largest size.

| Initial Elements | Initial load s | Ours load s | Theirs load s | Final load s | Full three-way plan s | Full resolved-snapshot oracle s |
|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 0.418 | 0.397 | 0.410 | 0.408 | 0.230 | 0.295 |
| 500,000 | 2.341 | 2.388 | 2.482 | 2.411 | 1.233 | 1.537 |
| 1,000,000 | 5.049 | 5.185 | 5.244 | 5.181 | 2.525 | 3.160 |
| 10,000,000 | 113.333 | 116.460 | 117.100 | 116.084 | 30.181 | 38.246 |

The four generated-row/hash oracle durations are separately retained alongside the four full-load durations. The latest post-finalization metadata revision is point-checked; it is not a fifth complete selected-state oracle. Full model-history inspection, backup/restore and crash recovery are outside this harness.

GNU peak RSS covers the whole process: initial fixture/import, native caches, all complete openings, four materialized selected snapshots, full-planner structures and the independently reconstructed oracle candidate. It is not steady-state preview memory, an isolated facade allocation result or a process-memory bound. Original native setup-session lease counts are checked for release. The facade's private occupancy is not exposed as a measured zero gauge; repeated successful calls under its fixed caps test a narrower boundary.

### Explicit workload limits and qualification

The report retains every configured cap. Adapter limits are N+16 records, 2 MiB per value, max(128*N, 512 MiB) aggregate raw bytes, 64 key bytes and 16 GiB apparent native file length. Native sessions use eight changes, 64 KiB raw batch bytes, 64 KiB preimage bytes, 128 point probes, eight pending objects and 2 MiB charged outstanding bytes. Integration preview limits are 256 shared point probes, 64 KiB shared accepted envelopes, 256 KiB cumulative staging, 16 logical keys, 64 KiB serialized plan JSON, 16 candidate changes and 64 KiB candidate charges. Candidate and batch caps also intersect the configured core limits.

Structural comparison retains default shared allowances of 1,000,000 node reads, 128 MiB node bytes, 100,000 structural changes, 2,048 pending tasks and 4,000,000 popped tasks. The shared touched-ID allowance remains 10,000. Workspace allowances are 100,000 ancestry/history visits, 100,000 retained workspace rows, 32 MiB workspace bytes and 128 MiB typed history bytes. Maximum staging reservations and accepted logical counters have different scope; allocator slack, native caches, parser scratch, point-lookup paths, caller inputs and process RSS remain separate. No hard elapsed-time limit or capacity guarantee follows from these settings.

This is one local serial synthetic clean-saved workload with two conflicts, fixed repeated endpoints and a short retained history. It does not qualify arbitrary large deltas, deep histories, all shapes, real geometry, permanent identity, dependency/semantic merging, editor undo/feed/overlays, network/shared admission, CPU-parallel execution, platform/power-loss behavior or production stability. It supplies no controlled causal timing comparison with older harnesses or implementations. The complete local collaboration specification remains broader than these measurements.

## Complete native comparison and explicit adoption (2026-10-23)

The [native comparison report](benchmarks/native-comparison-2026-10-23.json) records signed implementation `f60e190f0b4e6632113737c51ddb13924fb58f2e` with `129` frozen build-input hashes and executable `30729345b95d9387b37b8842dbf788ffa218047025075894818dc71d077cc58d`. One local process per size uses synthetic native codec-2/projection-1 records. Each initial snapshot contains N distinct Element records plus ten rows covering metadata, Type, View, Blob, Family and Journal namespaces. An unchanged one-MiB Blob remains outside changed-envelope staging. Six retained versions comprise the initial import and five fresh native batch commits.

The consumer validates its original baseline and prepares its exact old transaction-2 batch before a separate publishing session advances the selected branch. The five setup commits change a saved value, move another saved record between namespaces, add an overlay and tombstone, and remove a prior journal tombstone. The consumer then compares its unchanged private baseline against the final target 101 times in Saved mode and 101 times in Recovered mode. Every completed result contains six raw-record events; effective element changes are one Saved and three Recovered. Display limits do not truncate these complete events.

### Complete producer timings

Each row describes one mode's 101 calls, including its first call. The report retains every raw sample and its complete work counters. Quantiles describe individual producer calls, not import/opening, setup commits, adoption or an end-to-end user operation.

| Initial Elements | State | First ms | p50 ms | p95 ms | Maximum ms | Structural node reads | Native point probes | Envelope bytes | Cumulative staging charge bytes |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | Saved | 3.767 | 3.051 | 3.767 | 5.484 | 193 | 25 | 564 | 5,505 |
| 100,000 | Recovered | 4.190 | 3.516 | 5.821 | 6.669 | 193 | 31 | 648 | 7,416 |
| 500,000 | Saved | 3.628 | 3.295 | 4.069 | 4.724 | 256 | 25 | 564 | 5,505 |
| 500,000 | Recovered | 3.665 | 3.879 | 4.941 | 5.913 | 256 | 31 | 648 | 7,416 |
| 1,000,000 | Saved | 3.614 | 3.519 | 4.433 | 5.035 | 266 | 25 | 564 | 5,505 |
| 1,000,000 | Recovered | 5.111 | 4.058 | 4.884 | 5.618 | 266 | 31 | 648 | 7,416 |
| 10,000,000 | Saved | 4.478 | 4.051 | 4.966 | 5.782 | 352 | 25 | 564 | 5,505 |
| 10,000,000 | Recovered | 4.465 | 4.670 | 6.768 | 8.415 | 352 | 31 | 648 | 7,416 |

Read counters are logical accepted work, not physical disk reads. Repeated point probes and envelope copies are charged repeatedly; the structural counters exclude those point-lookup traversals and storage health checks. The prepared operation reserves the configured maximum staging allowance plus fixed metadata in the session ledger, independently of the smaller reported actual cumulative charge. Ledger caps bound outstanding operations in that session, not total process RSS.

### Setup, complete validation and whole-process memory

| Initial Elements | Initial full import s | Consumer complete opening s | Publisher complete opening s | Five setup commits aggregate ms | Complete initial load s | Complete final load s | Full Saved diff s | Full Recovered diff s | Peak RSS KiB |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.326 | 0.387 | 0.404 | 54.597 | 0.467 | 0.463 | 0.131 | 0.140 | 105,940 |
| 500,000 | 7.022 | 2.203 | 2.466 | 58.158 | 2.602 | 2.484 | 0.743 | 0.720 | 464,352 |
| 1,000,000 | 13.472 | 4.576 | 4.641 | 67.154 | 5.193 | 5.462 | 1.789 | 1.728 | 911,936 |
| 10,000,000 | 189.680 | 110.358 | 113.734 | 72.319 | 121.461 | 115.767 | 18.497 | 18.379 | 6,955,172 |

Fixture creation, retained old-batch preparation, complete generated-key/value oracle passes, historical-target preparation, adoption/refusal checks, exact old model retry, reopen and parent-history checks have separate raw `stages` fields. They are outside the 202 timed producer calls. The five setup commits have one aggregate timer, not individual commit-timing samples. Apparent database file length is reported separately from allocated disk space. Do not add phase quantiles to manufacture an end-to-end percentile.

At every size, including 10M, complete initial and final snapshots are loaded and every generated native key/value/count/ordered hash is checked. Both complete Saved and Recovered `diff` reports independently match the incremental reports. These full oracles run outside producer timers; they are not sampled or omitted at the largest size. The report also checks all six retained revision IDs and five parent links.

The measured final target is explicitly adopted only after the repeated comparisons. Adoption is an in-memory acknowledgment, not a new durable model commit. A historical target is refused when it is not the selected branch head; stale-base tokens cannot rewind the consumer. An exact retry of the old successful transaction-2 batch returns its original revision while the session remains at the adopted tip. Read-only comparisons, adoption, checks and retries preserve the model head and storage witness. Dropping all prepared objects releases the shared reservations.

Whole-process GNU peak RSS includes initial fixture construction, import, both full baseline openings, native caches, materialized selected snapshots and complete-diff structures. It is not steady-comparison memory or an isolated session-memory measurement. Initial opening is complete validation; no cold OS-cache condition is asserted. Repeated fixed-baseline comparisons and intervening checks exercise ordinary process/filesystem caches. This workload is distinct from earlier identity-only and write-session harnesses and does not establish a controlled causal timing comparison with them.

Configured comparison caps are 128 native point probes, 64 KiB accepted envelopes, 128 KiB cumulative staging, eight touched IDs and 100 samples, plus the core comparison defaults of 1,000,000 node reads, 128 MiB accepted node bytes, 100,000 changes, 2,048 pending tasks and 4,000,000 popped tasks. Session caps are eight declared changes, 64 KiB raw batch input, 64 KiB preimages, 64 probes, four pending operations and 1 MiB charged outstanding bytes. Adapter caps are N+16 raw records, 2 MiB per value, 64 key bytes, max(128*N, 512 MiB) aggregate raw bytes and 16 GiB native file length. These logical allowances exclude allocator/native-cache overhead and do not bound RSS or elapsed time.

This synthetic local result does not qualify arbitrary large changesets, all tree shapes, real geometry, permanent identity, semantic/dependency validity, editor feeds, network/shared review, full retained-history inspection, backup/restore, crash/power-loss behavior or production capacity. Limits and retained evidence remain explicit; no broad stability conclusion follows from the measurements.

## Cached protected native root reshaping (2026-10-23)

The [complete report](benchmarks/cached-structural-edits-2026-10-23.json) matches signed implementation `dcf6487f54c0b983b038cd36c0b507f41fc6c475`, with 124 fixed build-input hashes and one release executable (SHA-256 `e5395f161dead1eff71ae7b24435fde20fc0b56d0f2412fa238bb10aaa34355a`). Initial state and all six main request/revision/parent/root/transaction identities match the pinned historical structural-edit report. Times and read counters are independently measured. The new example includes an extra branch and different code; it is not an isolated causal before/after timing experiment.

Each initial model has N distinct 16-byte values over keys 0 through N, omitting the strict interior global minimum-priority key. Three alternating insert/delete cycles create six fresh main revisions. Promotion makes that key the root with two nonempty children; deletion restores the exact initial root CID. Bulk construction seeds the bounded private intrinsic-height cache. Each main commit asserts fewer than N/8 object reads, an executed threshold for this fixture rather than a general latency or complexity guarantee.

All three warm observations are retained below, rounded only for display. Commit includes protected native durability; the separate `verify_draft_revision` proof is UNCACHED. Three observations per operation do not establish latency percentiles. Object reads count provider fetches including paths/proof work, not physical pages or direct cache hits.

| Initial records | Warm main operation | Commits 1 / 2 / 3 (ms) | UNCACHED proofs 1 / 2 / 3 (s) | Object reads 1 / 2 / 3 |
|---:|---|---:|---:|---:|
| 100,000 | Root promotion | 8.808 / 21.397 / 20.793 | 0.131 / 0.125 / 0.118 | 38 / 30 / 30 |
| 100,000 | Two-child root deletion | 7.332 / 21.492 / 10.467 | 0.124 / 0.119 / 0.116 | 29 / 29 / 29 |
| 500,000 | Root promotion | 10.204 / 21.642 / 7.663 | 0.787 / 0.743 / 0.709 | 118 / 58 / 58 |
| 500,000 | Two-child root deletion | 20.567 / 20.401 / 22.849 | 0.813 / 0.735 / 0.753 | 55 / 55 / 55 |
| 1,000,000 | Root promotion | 32.928 / 22.601 / 21.786 | 1.540 / 1.630 / 1.518 | 116 / 70 / 70 |
| 1,000,000 | Two-child root deletion | 22.891 / 20.820 / 22.996 | 1.550 / 1.572 / 1.569 | 67 / 67 / 67 |
| 10,000,000 | Root promotion | 28.354 / 24.510 / 26.429 | 43.961 / 43.796 / 41.762 | 806 / 66 / 66 |
| 10,000,000 | Two-child root deletion | 8.819 / 10.353 / 24.307 | 47.244 / 42.255 / 42.415 | 63 / 63 / 63 |

A separate branch starts at final main, then the repository is closed/reopened to clear private height facts. Its first promotion asserts at least N reads; the next deletion reuses facts from that completed commit and asserts fewer than N/8. Both preserve the main head and reproduce the same promoted/restored roots. This is a private-height-cache-cold handle, not cold native/OS page caches.

| Initial records | Separate branch operation | Commit (ms) | UNCACHED proof (s) | Receipt retry (ms) | Object reads |
|---:|---|---:|---:|---:|---:|
| 100,000 | Private-cache-cold promotion | 195.418 | 0.122 | 0.205 | 100,028 |
| 100,000 | Following warm deletion | 21.772 | 0.122 | 0.182 | 44 |
| 500,000 | Private-cache-cold promotion | 988.235 | 0.704 | 0.201 | 500,058 |
| 500,000 | Following warm deletion | 23.934 | 0.719 | 0.182 | 115 |
| 1,000,000 | Private-cache-cold promotion | 1915.047 | 1.543 | 0.195 | 1,000,070 |
| 1,000,000 | Following warm deletion | 21.521 | 1.505 | 0.186 | 116 |
| 10,000,000 | Private-cache-cold promotion | 30727.515 | 43.024 | 0.252 | 10,000,066 |
| 10,000,000 | Following warm deletion | 12.490 | 45.529 | 0.219 | 805 |

Initial protected import and complete initial/final ordered payload oracles are separate timers. Every selected key and value, full count and streaming hash is checked at **all four sizes, including 10M**. Both branches finish at the initial model root, so the final full payload oracle covers their identical state. This is not complete retained-history graph verification.

| Initial records | Initial protected import (s) | Initial full oracle (s) | Final full oracle (s) | Whole-process peak (MiB) | Whole-process elapsed (s) |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.081 | 0.305 | 0.293 | 73.95 | 3.22 |
| 500,000 | 5.596 | 1.739 | 1.687 | 327.09 | 17.16 |
| 1,000,000 | 11.416 | 3.531 | 3.455 | 642.97 | 34.98 |
| 10,000,000 | 158.970 | 90.422 | 89.925 | 4159.71 | 752.89 |

Main immediate receipt retries remain distinct from proof reconstruction. Each reads one retained revision, inserts no object and preserves the head/witness. All raw observations are retained:

| Initial records | Warm main operation | Receipt retries 1 / 2 / 3 (ms) |
|---:|---|---:|
| 100,000 | Root promotion | 0.231 / 0.188 / 0.192 |
| 100,000 | Two-child root deletion | 0.182 / 0.240 / 0.202 |
| 500,000 | Root promotion | 0.196 / 0.191 / 0.185 |
| 500,000 | Two-child root deletion | 0.253 / 0.192 / 0.189 |
| 1,000,000 | Root promotion | 0.192 / 0.195 / 0.188 |
| 1,000,000 | Two-child root deletion | 0.192 / 0.203 / 0.204 |
| 10,000,000 | Root promotion | 0.220 / 0.251 / 0.213 |
| 10,000,000 | Two-child root deletion | 0.226 / 0.223 / 0.214 |

At 10M the first warm promotion reads 806 objects and takes 28.354 ms; subsequent main promotions read 66, while main deletions read 63. Its separate uncached main proofs take 41.762 to 47.244 seconds. The cold promotion takes 30,727.515 ms (30.728 seconds), reading 10,000,066 objects; the following warm deletion takes 12.490 ms and reads 805. The 1M first warm promotion takes 32.928 ms, the largest warm main commit in these four runs. Those first/max observations are not excluded. The late first-main proof at 10M takes 28.401 seconds; its receipt retry takes 0.257 ms, and the late first-branch receipt retry takes 0.110 ms.

All eight fresh edits have separate uncached transition proofs, and the first main proof is repeated after reopen: nine proof calls per size. There are eight immediate receipt retries and two late retries. Six main and two branch parent links, exact original receipts, current heads and witness invariance around read-only/retry operations are checked. The dropped bulk request is not retried. Later cycles and the cold branch deduplicate canonical objects retained by the first main cycle; every later fresh operation still creates a new revision. Exact receipt retry is not a full transition proof.

The initial full oracle precedes main edits; proofs and receipt checks intervene before subsequent samples. They can warm ordinary caches without populating the private mutation-height cache. Per-edit request construction, assertions and witness hashing are outside the three sample timers and have no individual timing fields. Initial bulk construction/priority selection, native/private caches, independent proofs, payload oracles and cleanup all contribute to whole-process RSS. At 10M its peak is 4,259,544 KiB (4,159.71 MiB); this does not isolate cache overhead or establish a memory improvement. The committed and staged cache ceilings are each 65,536 logical entries, not RSS bounds. Apparent database length excludes guard/redo storage, allocated-block accounting and transient overlap.

The measured source retains the depth-256 invariant and fixed 32,000,000 additional shape-fetch allowance, with uncached independent inspection. One local Linux process per size, three repeated warm cycles and one separate-branch pair do not qualify arbitrary tree shapes, broad edits, concurrency, network/shared admission, complete maintenance/recovery, power loss, real geometry/editor workloads or production stability. The historical uncached report remains unchanged and scoped to its exact implementation.

## Protected native root reshaping (2026-10-23)

The [complete report](benchmarks/structural-edits-2026-10-23.json) matches signed implementation `d65788863fb8def9d98063f3a8b694dcfd72a576`, with 121 fixed build-input hashes and one release executable across all four sizes. This measures the explicit depth-proof fallback, not the earlier existing-value update workload. Each initial model has N distinct 16-byte opaque values, using keys 0 through N with the strictly interior global minimum-priority key omitted. Inserting that key makes it the root with two nonempty children; deleting it must restore the exact initial root CID.

Three alternating cycles produce six real fresh-transaction commits per size. The following table retains every commit/proof observation instead of inferring percentiles from three samples. Values are rounded to three decimal places; the JSON retains full precision. Each pair is **durable commit / separate exact-transition verification**, in seconds. Commit includes protected native durability; verification runs `verify_draft_revision` read-only after that commit. The object-read counter belongs to the commit and includes ordinary paths plus the complete affected-subtree depth proof; it is not a physical page-I/O counter.

| Initial records | Operation | Cycle 1 commit / proof (s) | Cycle 2 commit / proof (s) | Cycle 3 commit / proof (s) | Object reads per commit |
|---:|---|---:|---:|---:|---:|
| 100,000 | Root promotion | 0.141 / 0.126 | 0.159 / 0.125 | 0.139 / 0.121 | 100,030 |
| 100,000 | Two-child root deletion | 0.153 / 0.122 | 0.134 / 0.126 | 0.153 / 0.127 | 100,029 |
| 500,000 | Root promotion | 0.820 / 0.779 | 0.809 / 0.763 | 0.824 / 0.765 | 500,058 |
| 500,000 | Two-child root deletion | 0.839 / 0.835 | 0.811 / 0.773 | 0.820 / 0.771 | 500,055 |
| 1,000,000 | Root promotion | 1.718 / 1.636 | 1.748 / 1.673 | 1.700 / 1.624 | 1,000,070 |
| 1,000,000 | Two-child root deletion | 1.760 / 1.661 | 1.730 / 1.635 | 1.686 / 1.620 | 1,000,067 |
| 10,000,000 | Root promotion | 45.859 / 48.628 | 47.154 / 80.946 | 46.815 / 46.930 | 10,000,066 |
| 10,000,000 | Two-child root deletion | 47.648 / 47.757 | 77.225 / 48.485 | 45.427 / 45.714 | 10,000,063 |

Initial import and both complete ordered snapshot oracles are separately timed, outside those edit/proof samples. Every key and value, complete count and streaming hash is checked against the index-generated expectation at **all four sizes, including 10M**. Initial/final model roots and ordered key/value hashes match. This is stronger selected-snapshot coverage than sampling, but it is not complete retained-history graph verification.

| Initial records | Initial protected commit (s) | Initial full oracle (s) | Final full oracle (s) | Whole-process peak (MiB) | Whole-process elapsed (s) |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.063 | 0.307 | 0.311 | 67.25 | 3.52 |
| 500,000 | 5.766 | 1.774 | 1.788 | 320.40 | 20.03 |
| 1,000,000 | 11.737 | 3.815 | 3.762 | 635.86 | 41.78 |
| 10,000,000 | 160.527 | 94.167 | 66.079 | 4154.15 | 984.90 |

Exact receipt retries are a separate path: each reads one retained revision and inserts no objects. They do not rerun the full transition proof. Raw immediate retry observations, in cycle order, are:

| Initial records | Operation | Cycle 1 / 2 / 3 receipt retry (ms) |
|---:|---|---:|
| 100,000 | Root promotion | 0.250 / 0.192 / 0.186 |
| 100,000 | Two-child root deletion | 0.185 / 0.194 / 0.183 |
| 500,000 | Root promotion | 0.251 / 0.190 / 0.232 |
| 500,000 | Two-child root deletion | 0.199 / 0.208 / 0.198 |
| 1,000,000 | Root promotion | 0.204 / 0.240 / 0.205 |
| 1,000,000 | Two-child root deletion | 0.200 / 0.247 / 0.190 |
| 10,000,000 | Root promotion | 0.346 / 0.844 / 13.981 |
| 10,000,000 | Two-child root deletion | 0.316 / 0.290 / 14.049 |

At 10M, the second deletion commit is 77.225 seconds and the second promotion proof is 80.946 seconds; these observations remain in the table and raw report. The last two immediate receipt retries take 13.981/14.049 ms despite reading only one revision. The late first-operation proof after normal reopen takes 31.215 seconds, while its receipt retry takes 0.220 ms and leaves the latest head unchanged. These timings are not cold-cache conditions or isolated before/after comparisons.

Each edit and request-level transition proof has the fixed 32,000,000 additional shape-fetch allowance and depth limit 256. Every fresh commit asserts at least N object reads. Later cycles reuse canonical objects retained by the first: at 10M, the first promotion inserts 33 objects, subsequent promotions only their new revision, and each deletion only its new revision. Deduplication does not remove the repeated depth scans in this measured implementation. No height cache is included in this measured source.

The initial full oracle precedes the first edit; each complete transition proof and retry also intervenes before subsequent edits, warming ordinary native/OS caches. Normal reopen is not a cold-start test. All six structural requests have immediate exact retry checks; a late retry verifies original receipt identity without head rewind, and six parent links plus source-bound witness invariance around read-only/retry operations are checked. The dropped bulk-import request is not retried. No restoration or physical fault is induced.

The 10M whole-process peak is 4,253,852 KiB (4,154.15 MiB), covering bulk input/build, caches, structural edits, complete snapshot oracles and cleanup; it is not incremental proof memory. Apparent database file length is reported separately and excludes guard/redo files, filesystem allocation and transient overlap. Single local Linux processes, short histories and synthetic 16-byte values do not qualify real geometry, editor interaction, arbitrary workloads, concurrent/network use, full maintenance/recovery, power loss or production stability. The measured large structural scans do not replace or invalidate the separately scoped historical value-update reports.

## Streaming native-session baseline (2026-10-23)

The [complete report](benchmarks/streaming-native-sessions-2026-10-23.json) matches signed implementation `5248402a1e40b4a934cd26310af1531996593ded`, with all 119 build-input hashes fixed and one release executable for all four sizes. The workload source is byte-identical to the earlier native-session harness. For every size, the initial revision and complete initial write-statistics object exactly match the pinned historical report; canonical projection remains unchanged. These are separate process runs with ordinary caches and shared-machine scheduling, not isolated or cold-cache before/after timing comparisons.

Opening now borrows payload slices in a complete pinned traversal and shares native-envelope validation with the full loader and `NativeSnapshot::validate`. It still reads and hashes the entire selected model and temporarily retains O(saved IDs) bounded identity memory. The complete synthetic import, 101 sequential unique-transaction edits of one Element and three supplemental commits are unchanged. This is not constant-memory opening, an editor workload or semantic model validation.

| Initial Elements | Full import (s) | Full session opening (s) | Durable commit p50 / p95 (ms) | Whole-process peak (MiB) |
|---:|---:|---:|---:|---:|
| 100,000 | 1.290 | 0.407 | 6.926 / 10.416 | 96.85 |
| 500,000 | 6.649 | 2.294 | 8.342 / 14.511 | 446.73 |
| 1,000,000 | 14.013 | 5.378 | 8.720 / 10.253 | 883.46 |
| 10,000,000 | 200.774 | 123.260 | 9.245 / 10.997 | 6791.19 |

| Initial Elements | Preview p50 / p95 (ms) | Prepare p50 / p95 (ms) | Exact retry p50 / p95 (ms) |
|---:|---:|---:|---:|
| 100,000 | 0.135 / 0.223 | 0.328 / 0.577 | 0.273 / 0.421 |
| 500,000 | 0.154 / 0.513 | 0.426 / 1.173 | 0.360 / 1.075 |
| 1,000,000 | 0.180 / 0.338 | 0.442 / 0.680 | 0.500 / 0.742 |
| 10,000,000 | 0.207 / 0.324 | 0.515 / 0.773 | 0.587 / 0.765 |

Each phase retains all 101 samples, including its first observation. Preparation includes replacement/input construction; commit includes protected native durability and retry verifies the retained transition. These separate phase quantiles must not be added into an end-to-end percentile. First and maximum observations remain visible:

| Initial Elements | Preview first / maximum (ms) | Durable commit first / maximum (ms) |
|---:|---:|---:|
| 100,000 | 0.177 / 0.249 | 21.875 / 32.039 |
| 500,000 | 0.269 / 0.739 | 23.490 / 40.569 |
| 1,000,000 | 0.354 / 0.401 | 24.182 / 37.490 |
| 10,000,000 | 4.372 / 4.372 | 24.660 / 24.660 |

The 10M first preview is 4.372 ms despite its 0.207 ms median; the first commit is also its maximum, 24.660 ms versus its 10.997 ms p95. The 500k maximum commit is 40.569 ms versus its 14.511 ms p95. Full raw samples retain the remaining outliers. Every ordinary preparation still makes three point probes and copies 48 projected preimage bytes; this excludes preview, tree/page reads, repeated health checks and cache work. The unchanged one-MiB Blob is not read by these preparations.

The three supplemental fresh commits are timed together outside the 101 samples, covering atomic Element-to-Type placement and present-empty insertion/deletion. The late first-operation retry preserves cursor/head/witness and all reservations are released. Normal reopen checks 104 parent links and 282 historical/current points. Complete raw snapshot equality and an independent full-import root oracle execute through 1M outside edit timers; the 10M post-edit full oracle is explicitly false/null, with sampled historical/current checks instead.

The 10M whole-process peak is 6,954,180 KiB (6,791.19 MiB), including fixture/projection/import, full baseline validation, native caches and cleanup; smaller runs additionally execute their full oracles. This does not isolate opening or steady-session memory and supports no measured memory-reduction claim. Apparent database lengths exclude guard/redo files and transient overlap. One exploratory process per size and repeated edits to one key do not qualify arbitrary or adversarial tree shapes, broad batches, long histories, real geometry, editor feeds, full graph maintenance, networking, non-Linux runtime, physical power loss or stable production storage. The historical report below retains its original implementation and values.

## Incremental native-record sessions (2026-10-23)

The [complete report](benchmarks/incremental-native-sessions-2026-10-23.json) matches signed implementation `bfd7a104837e1619a4f73a1653aaa24ab67872e6`. All 117 recorded build-input hashes match that implementation and the unchanged final checkout; one release executable is used for all four sizes. N counts structural schema-1 Element records, with N+10 native rows spanning all seven namespaces and N+11 projected rows including the manifest. The initial commit inserts exactly 2*N+23 immutable CAS objects. Unknown metadata/header bytes and an unchanged one-MiB opaque Blob are retained.

| Initial Elements | Full import (s) | Full session opening (s) | Durable commit p50 / p95 (ms) | Whole-process peak (MiB) |
|---:|---:|---:|---:|---:|
| 100,000 | 1.262 | 0.410 | 8.219 / 10.527 | 96.53 |
| 500,000 | 6.721 | 2.521 | 7.640 / 9.975 | 446.63 |
| 1,000,000 | 14.909 | 5.980 | 8.732 / 9.955 | 883.30 |
| 10,000,000 | 209.730 | 128.372 | 9.755 / 11.027 | 6790.96 |

Each case performs 101 actual sequential one-record edits to the same Element, with distinct transactions, revisions and scalar values. Each phase below has 101 samples; input construction is included in preparation, and protected native durability is included in commit. The first sample remains included, not excluded as a warm-up. Phase quantiles must not be added to claim an end-to-end quantile.

| Initial Elements | Preview p50 / p95 (ms) | Prepare p50 / p95 (ms) | Exact retry p50 / p95 (ms) |
|---:|---:|---:|---:|
| 100,000 | 0.150 / 0.287 | 0.381 / 0.701 | 0.319 / 0.586 |
| 500,000 | 0.144 / 0.257 | 0.385 / 0.646 | 0.328 / 0.584 |
| 1,000,000 | 0.176 / 0.310 | 0.424 / 0.649 | 0.471 / 0.703 |
| 10,000,000 | 0.190 / 0.294 | 0.490 / 0.684 | 0.519 / 0.725 |

At 10M, the first preview takes 46.022 ms while its median is 0.190 ms; it remains in the raw sample set. The maximum durable commit is 48.805 ms, above its 11.027 ms p95. These observations do not constitute cold-cache trials or repeated-run confidence intervals. Every one-record preparation makes three point probes and copies 48 projected preimage bytes; those counters exclude the separate preview, underlying tree-node/page reads, health checks and cache work.

Fixture construction, full initial import and complete baseline validation are separate timers; the full fixture is dropped before opening the session. Import versions an in-memory synthetic `NativeSnapshot`; native-file decoding/export and editor work are not timed. Three supplemental fresh commits, timed together outside the 101 samples, exercise an atomic Element-to-Type move and insertion/deletion of a present-empty opaque Blob. A late retry of the first edit preserves the final session cursor, branch head and witness hash; all outstanding reservations are released.

After normal close/reopen, all 104 new parent links and 282 historical/current raw-record point assertions pass. Complete initial/final snapshot equality and a separate full-import root oracle run through 1M outside steady timers. At 10M that post-edit full oracle is explicitly omitted; initial session opening still fully validates its selected baseline. This is not full retained-history graph verification, backup/restore or adversarial recovery qualification.

Peak RSS covers fixture construction, projection/import, full baseline validation, native caches and the optional oracle, not steady-session memory. At 10M it is 6,953,940 KiB (6,790.96 MiB); oracle execution differs between sizes. Final database sizes in the JSON are apparent `repository.redb` lengths, excluding guard/redo files and transient overlap; smaller cases also retain an extra oracle branch/commit. Explicit per-case adapter/session quotas are recorded. One exploratory process per size, ordinary caches, a short history and repeated edits to one key do not qualify broad batches, actual building geometry, editor feeds, concurrent users, non-Linux runtimes, networking or physical power loss. Historical reports below retain their named source and scope.

## Incremental identity comparison (2026-10-23)

The [complete report](benchmarks/incremental-comparison-2026-10-23.json) matches implementation `40a1b52fde79e9665aaf26904cd7cc0f27100d1f`. One release executable compares immutable trees over 100k, 500k, 1M and 10M distinct sixteen-byte records. Each case retains a separately timed first call and 101 raw repeated latencies. The inserted key wins the deterministic priority over all N+1 fixture keys, exercising a root change; removal is its reverse comparison, not a timed deletion commit.

| Records | Same revision p50 (ms) | Equal roots p50 (ms) | Value edit p50 / p95 (ms) | Root insertion p50 / p95 (ms) | Reverse removal p50 / p95 (ms) |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 0.058 | 0.058 | 0.164 / 0.220 | 0.160 / 0.175 | 0.164 / 0.174 |
| 500,000 | 0.103 | 0.061 | 0.148 / 0.200 | 0.265 / 0.317 | 0.265 / 0.328 |
| 1,000,000 | 0.061 | 0.062 | 0.202 / 0.299 | 0.344 / 0.563 | 0.317 / 0.421 |
| 10,000,000 | 0.060 | 0.059 | 0.236 / 0.347 | 0.307 / 0.348 | 0.324 / 0.402 |

| Records | Value edit node fetches / encoded bytes | Root insertion node fetches / encoded bytes | Reverse removal node fetches / encoded bytes |
|---:|---:|---:|---:|
| 100,000 | 48 / 5,472 | 44 / 4,872 | 44 / 4,872 |
| 500,000 | 36 / 4,248 | 86 / 9,924 | 86 / 9,924 |
| 1,000,000 | 54 / 6,180 | 104 / 11,856 | 104 / 11,856 |
| 10,000,000 | 70 / 8,260 | 98 / 11,244 | 98 / 11,244 |

Both equal-root cases fetch zero tree nodes; they still read two bounded revisions and validate native storage health. The counters count repeated node fetches and exclude those fixed reads, native page/cache I/O and callback work. Comparison returns old/new blob identities without loading value payloads. It intentionally skips equal root objects and their descendants, including missing/corrupt skipped content; these timings are not complete integrity verification.

Full sorted-record reference comparisons validate all four selected snapshots through 1M outside query timers; 10M explicitly uses expected edits, reverse comparisons and point/history checks instead. Branch heads, original transaction retries and witness hashes remain unchanged. One exploratory process and repeated cached pairs provide no worst-case or production capacity guarantee. Whole-process RSS includes bulk construction and the reference oracle where enabled. The adapter still imports/validates complete native snapshots; editor feeds, semantic comparison, geometry and synchronization remain separate work. See [API scope](INCREMENTAL-COMPARISON.md).

## Explicit prepared-state recovery (2026-10-23)

The [complete report](benchmarks/prepared-recovery-2026-10-23.json) matches implementation `7da11d783ff920de1dc7054b537a3b68f48c4863`. Each unsigned synthetic model has two committed revisions over distinct sixteen-byte values. The fixture changes only the canonical witness envelope to Prepared while the database already contains the proposed state. This measures the actual recovery APIs, rather than an induced crash, earlier-state recovery or signed-policy finalization. An independent account store is used with no enrolled authority or pending policy operation.

| Records | Preparation (s) | Private destination staging (s) | Ready-candidate coordination (s) | Three recovery phases (s) | Whole-process peak (MiB) |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 5.650 | 3.917 | 0.350 | 9.916 | 102.66 |
| 1,000,000 | 78.486 | 51.623 | 4.720 | 134.829 | 831.43 |
| 10,000,000 | 1045.987 | 722.739 | 24.113 | 1792.839 | 4156.26 |

The three-phase total sums nonoverlapping timers. Preparation and private staging include full reconstruction, canonical export/restore and graph verification; the coordination timer uses the already-staged candidate and includes source fingerprint scans. Initial loading, fixture construction and final checks are separate in the JSON. Source database/witness hashes and all source file lengths remain unchanged, and historical/current samples plus exact transaction replay pass. Final checks do not repeat full graph verification.

RSS covers the whole process. Apparent file lengths omit filesystem allocation and overlapping temporary copies. Driver-observed wall time includes up to roughly one second of polling delay. One exploratory run per size does not establish confidence intervals, geometry/editor capacity, signed-policy or ancestor recovery throughput, long-history behavior, physical power-loss durability or other target runtimes. Historical measurements below retain their own source and scope.

## Independent native storage floors (2026-10-23)

The [machine-readable report](benchmarks/guarded-storage-2026-10-23.json) matches implementation `07b9b05600bf19e0297fdd35856d6731e700504a`. One Linux x86-64 release executable records 100k, 1M and 10M distinct sixteen-byte values, followed by twenty one-record edits per size. Timers include retained redo verification/sync, immutable floors, Prepared/Completed witness publication and immediate two-phase native commits. Repository bootstrap and baseline input construction are excluded.

| Records | Initial commit (s) | Edit median (ms) | Edit p95 (ms) | Retained redo (bytes) | Peak process RSS (KiB) |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.017 | 6.898 | 8.947 | 22,089,413 | 68,816 |
| 1,000,000 | 11.522 | 8.091 | 9.367 | 220,093,340 | 651,168 |
| 10,000,000 | 155.084 | 8.731 | 10.052 | 2,200,113,610 | 4,254,588 |

Raw sorted edit samples and independently verified source/binary hashes are retained in the report. Apparent database and guard-file lengths exclude allocation details and transient overlapping spool/redo copies; RSS covers the entire process. Point assertions verify the sampled original/current values, not full 10M graph verification or recovery performance. This run does not qualify native building geometry, views, network collaboration, long histories, physical power loss or non-Linux target runtime. That source predates the implemented explicit Prepared recovery and does not measure its coordination. Historical measurements below retain their original source and timing boundaries.

Updated 2026-10-23. This report collects the available measurements without treating different workloads as equivalent. The source JSON files retain full precision and provenance. Times in the tables are rounded; MiB means 1,048,576 bytes and GiB means 1,073,741,824 bytes.

The completed reports below distinguish unattributed local storage, full-history maintenance, signed **proposal retention without model application**, actual signed model application, signed application through independent host-trust coordination, native-record import, persistent local conflict review, complete-history offline exchange, temporary native mutation capture, independent persistent native storage floors, explicit prepared-state recovery, and incremental identity comparison. Actual **10,000,000-element** runs, or 10,000k, are measured rather than extrapolated. The coordinated snapshot at `6ad3327` includes full verification and source-deleted recovery at 10M; the patched `d46c8f0` follow-up separately measures full maintenance at 100k and edits-only at 10M, with skipped maintenance explicitly null.

## Conditions and interpretation

All completed reports declare release-mode Rust 1.99.0 builds on Linux x86-64 and local native storage. They are exploratory single runs per size. The core-store reports use synthetic 16-byte opaque element values; the separate native-record adapter and integration workloads below use structural MessagePack element fixtures. Sample medians and p95 describe edits within those runs; they are not repeated-run confidence intervals or production regression thresholds.

The authority and signed-realization reports record an Intel Core i9-9880H, eight physical cores and sixteen logical processors, approximately 61.5 GiB of operating-system-reported RAM, Ubuntu 26.04.1 LTS, and local NVMe storage with ext4. The older two reports record a less detailed environment; their JSON does not independently attest the same complete hardware configuration. Each process builds a fresh temporary repository. Ordinary operating-system cache state is retained, with no enforced cold cache or exclusive CPU scheduling.

Peak resident memory is the **whole process**, including initial model input/construction, native database caches, and later work. It is not incremental edit or authentication memory. Database file length is the apparent file length reported by filesystem metadata, not measured allocated filesystem blocks. It includes preallocated/free database pages and differs from logical retained object bytes and canonical backup size. No report here measures BIM geometry, view calculation, semantic merging, WAN/LAN synchronization, protected credential providers, physical power loss, or production multiuser capacity.

The reports were produced from distinct implementation snapshots. Their recorded harness hashes and, where available, executable/source-file hashes identify the measured implementation. They are not a controlled before/after comparison across one identical binary.

## Unattributed local storage

Source: [local-store JSON](benchmarks/local-store-2026-10-23.json), native local draft profile 1. Each size contains twenty single-record edits after the initial load. The benchmark checks both the edited value and its retained initial value. These commits have no verified author or shared-admission claim.

| Elements | Initial commit, s | Edit median, ms | Edit p95, ms | Database file length, MiB | Whole-process peak, MiB |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 0.561 | 0.764 | 1.347 | 32.13 | 66.67 |
| 500,000 | 3.206 | 0.925 | 15.000 | 257.00 | 319.73 |
| 1,000,000 | 6.747 | 1.011 | 1.678 | 514.00 | 635.67 |

| Elements | Initial CAS objects | Initial logical object bytes | Maximum objects read per edit | Maximum inserted bytes per edit | Whole-process elapsed, s |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 200,001 | 10,600,101 | 71 | 4,162 | 0.60 |
| 500,000 | 1,000,001 | 53,000,101 | 69 | 4,076 | 3.32 |
| 1,000,000 | 2,000,001 | 106,000,101 | 67 | 3,990 | 6.89 |

An element count is not a native CAS-object count: each model has blobs and immutable tree nodes, plus revisions. These bounded single-edit reads and writes provide evidence of incremental storage work. They do not prove worst-case logarithmic behavior for adversarial IDs or predict geometry regeneration time. The 500,000-element p95 is retained as measured rather than smoothed away.

## Full-history inspection, backup, and restore

Source: [maintenance JSON](benchmarks/maintenance-2026-10-23.json), canonical backup profile 1. Every run retains eleven revisions. Backup, restore, and re-export times **include verification**; standalone verification is a separate operation, so these columns are not additive phases of one operation.

| Elements | Verify, s | Backup with verification, s | Restore with verification, s | Re-export with verification, s | Backup, MiB |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.190 | 1.295 | 1.525 | 1.271 | 17.76 |
| 500,000 | 8.096 | 8.881 | 9.834 | 8.703 | 88.72 |
| 1,000,000 | 17.370 | 18.465 | 20.818 | 18.516 | 177.41 |

| Elements | Objects inspected | Retained revisions | Restored snapshot matches | Whole-process peak, MiB | Whole-process elapsed, s |
|---:|---:|---:|:---:|---:|---:|
| 100,000 | 200,168 | 11 | Yes | 66.78 | 5.98 |
| 500,000 | 1,000,178 | 11 | Yes | 319.99 | 38.84 |
| 1,000,000 | 2,000,188 | 11 | Yes | 635.82 | 82.21 |

Full inspection and independent recovery read the retained graph, so their cost grows with retained content rather than with one changed element. These results are not signed-history or large-resource measurements. Restore success and canonical re-export equality do not qualify every filesystem's power-loss behavior.

## Signed proposals retained without applying their edits

Source: [authority-journal JSON](benchmarks/authority-journal-2026-10-23.json), native authority profile 2. Each run has one unchanged model revision, 64 signed controls, 100 individually retained proposals at the current checkpoint, and a further 1,000 proposals committed in **one atomic batch**. The batch spans 63 historical checkpoints and the current checkpoint. Its edits are not applied and its hash-only payload closure is not admitted as verified.

Preparation and signing are outside the retention timers. Signing includes canonicalization, Ed25519 signing, and verification of provider output. The current policy cache is warmed by control appends. No caller-supplied minimum checkpoint is used for these timing calls; the optional guard path is included. Batch throughput is not the throughput of individually durable model edits or network admission.

| Elements | Individual retention median, ms | Individual retention p95, ms | 1,000-proposal batch, ms | Batch proposals/s | Full model/journal verify, s |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 0.525 | 1.135 | 75.703 | 13,209.5 | 1.277 |
| 500,000 | 0.524 | 1.114 | 78.961 | 12,664.4 | 8.115 |
| 1,000,000 | 0.528 | 1.070 | 79.314 | 12,608.2 | 17.368 |

| Elements | Single intent preparation median / p95, ms | Single signing median / p95, ms | Batch preparation total, ms | Batch signing total, ms |
|---:|---:|---:|---:|---:|
| 100,000 | 0.003263 / 0.003681 | 0.073292 / 0.084531 | 3.809 | 81.566 |
| 500,000 | 0.003212 / 0.003527 | 0.075548 / 0.078438 | 3.319 | 78.647 |
| 1,000,000 | 0.003235 / 0.003632 | 0.072135 / 0.115032 | 3.594 | 81.168 |

| Elements | Initial model commit, s | Authority setup, ms | Final database file length, MiB | Whole-process peak, MiB | Whole-process elapsed, s |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 0.592 | 48.185 | 32.13 | 67.49 | 2.16 |
| 500,000 | 3.317 | 44.971 | 257.00 | 320.48 | 11.78 |
| 1,000,000 | 6.852 | 46.846 | 514.00 | 636.36 | 24.65 |

All three runs verified an unchanged model head, sampled initial values, and native object counts/bytes. The journal occupies 1,366,544 logical key/value bytes in each workload. The database file length happened to remain unchanged after retention because existing page capacity could hold the extra rows; this does not mean the journal used zero storage. The JSON additionally preserves per-phase resident samples, input-generation time, individual/batch timing ranges and totals, CPU time, exact source hashes, and model-preservation checks.

## Actual signed local model application

Source: [signed-realization JSON](benchmarks/signed-realization-2026-10-23.json), native profile 3. All four sizes, including **10,000,000 logical elements**, completed sequentially on one final release executable after the independent scratch-budget correction. Its SHA-256 is `a5f56a47d1f1c25daef20a491d7ecd38f30a2a6aaa9a06be566ea7b4681feb54`. The report records the base revision, exact source-file hashes, no source changes during measurement, hardware, quotas, and full-precision results.

Each fresh-process run starts with an unattributed draft of 16-byte opaque values, then applies 100 individually durable signed edits to 100 distinct records. It retains 101 native revisions, one signed enrollment control, 100 signed realizations/descriptors, and two shared typed resources: a 1 MiB blob plus its manifest. Every realization supplies the remembered policy checkpoint and expected current policy. Twenty exact retries of the first edit follow all 100 edits; one further historical retry is checked after independent restoration. Operating-system caches were not flushed.

Preparation clones the complete shared graph and derives the exact request/read commitments. Signing includes canonicalization, Ed25519 signing, and producer-output verification. Those phases are outside the full realization timer. The **full realization** timer includes supplied-resource validation and repeated hashing, authority and read/head checks, immutable evidence/model writes, and immediate local durability. Reusing stored content does not remove the cost of validating each resupplied input graph.

| Elements | Initial input preparation, ms | Initial draft commit, s | Authority/binding setup, ms | Shared resource fixture setup, ms |
|---:|---:|---:|---:|---:|
| 100,000 | 4.389 | 0.613 | 3.720 | 8.597 |
| 500,000 | 23.833 | 3.304 | 2.948 | 8.680 |
| 1,000,000 | 56.178 | 6.872 | 3.409 | 8.678 |
| 10,000,000 | 471.584 | 108.333 | 11.734 | 15.689 |

| Elements | Preparation median / p95, ms | Signing median / p95, ms | Full signed realization median, ms | Full signed realization p95, ms |
|---:|---:|---:|---:|---:|
| 100,000 | 4.382 / 4.857 | 0.090 / 0.132 | 18.753 | 20.595 |
| 500,000 | 4.337 / 5.041 | 0.094 / 0.145 | 18.830 | 21.535 |
| 1,000,000 | 4.293 / 4.806 | 0.097 / 0.137 | 18.592 | 20.336 |
| 10,000,000 | 4.339 / 5.093 | 0.090 / 0.141 | 19.265 | 21.112 |

| Elements | Full exact retry median, ms | Full exact retry p95, ms | First restored retry with cold authority-policy cache, ms |
|---:|---:|---:|---:|
| 100,000 | 17.564 | 18.261 | 17.989 |
| 500,000 | 17.942 | 21.451 | 16.606 |
| 1,000,000 | 17.196 | 19.675 | 17.587 |
| 10,000,000 | 18.847 | 23.816 | 17.924 |

The restored retry's **authority-policy cache** is initially empty. Restore and subsequent value, descriptor, and resource reads have already exercised operating-system/native caches; this is not a cold-filesystem or cold-device test. Retries include full validation of the resupplied graph and preserve the original realized revision without rewinding the newer branch head.

| Elements | Full model/authority/realization verification, s | Backup including verification, s | Restore including verification, s | Canonical backup, MiB |
|---:|---:|---:|---:|---:|
| 100,000 | 1.317 | 1.396 | 1.729 | 19.35 |
| 500,000 | 8.292 | 8.880 | 10.026 | 90.34 |
| 1,000,000 | 17.864 | 18.922 | 21.806 | 179.04 |
| 10,000,000 | 284.083 | 299.228 | 330.466 | 1775.58 |

| Elements | Native CAS objects inspected | Native logical object bytes, MiB | Final database file length, MiB | Restored database file length, MiB | Whole-process peak, MiB | Whole-process elapsed, s |
|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 202,358 | 10.36 | 32.13 | 32.13 | 67.71 | 7.83 |
| 500,000 | 1,002,603 | 50.83 | 257.00 | 128.50 | 320.88 | 33.39 |
| 1,000,000 | 2,002,623 | 101.37 | 514.00 | 257.00 | 636.74 | 68.40 |
| 10,000,000 | 20,003,216 | 1011.25 | 4096.00 | 2056.00 | 4154.66 | 1026.74 |

The final apparent database length equals its post-initial-load length in each run because existing database page capacity accommodates these 100 edits. The restored database can have a different file length while retaining the same logical history. Neither figure measures allocated filesystem blocks. Ten million logical elements produce **20,003,216** retained native CAS rows in this workload; they are not ten million fully modeled building components.

Each run retains 1,048,701 canonical resource bytes and 85,400 canonical descriptor bytes. The complete realization tables account for 1,196,701 logical key/value bytes, and authority tables for 121,161 bytes. The same resource graph is supplied across all new edits (104,870,100 canonical bytes in total) and twenty retries (20,974,020 bytes). These are input totals, not additional retained copies. The benchmark observes two stored resources; a separate instrumented regression verifies exactly two stored resource-body hashes across 100 retained descriptors. That regression's private counter is not presented as a measured benchmark counter.

All four runs check initial values, all 100 edited values, original retry identities and unchanged current heads on retry. Each closes and deletes the source repository before restoring from the backup into a new directory, then checks signed history, descriptors, resources, values, and a historical retry. These checks establish independent recovery of this measured local profile, not network admission or physical power-loss qualification.

The 10-million-element run uses explicitly raised benchmark quotas: 10 million initial changes and 256 MiB combined initial replacements; maintenance permits 25 million native objects, 16 GiB authoritative logical bytes, and 3,600 seconds per operation. The smaller runs use 32 MiB initial replacement budgets and default maintenance quotas of 10 million objects, 4 GiB authoritative bytes, and 600 seconds. All use a separate 64 MiB transition-overlay scratch allowance, 100,000 pending entries, 32 MiB descriptor cap, and the same fixed signed-edit input profile. Production defaults are unchanged. Capacity preflight safety margins are not measured minimum hardware requirements.

These are one-run storage/API workloads on one workstation, with only 100 signed revisions per size and a synthetic declared graph. They do not establish heterogeneous BIM capacity, long-history latency, semantic dependency completeness, editor/view performance, or shared collaboration capacity.

## Signed model application with independent host trust

Source: [host-trust JSON](benchmarks/host-trust-2026-10-23.json), native model profile 3 plus independent host-trust profile 1. Both **100,000** and **10,000,000** logical elements completed sequentially on one frozen release executable. Its SHA-256 is `244acdb07db3454289711271ba39b0074b802504c0863f461691f74ce4eb6f0e`; the report retains 35 source-input hashes, capacity preflight, full-precision values and measurement boundaries. This is a separately measured implementation snapshot, so it does not isolate host-trust overhead from other source, cache or background-load differences.

The workload retains the earlier signed-realization harness's 100 individually durable one-element edits, 100 distinct changed records, one enrollment control, shared 1 MiB blob plus manifest, twenty historical retries, full inspection, and source-deleted independent restoration. Every authority registration, control append, realization and retry uses the host coordinator. An explicitly confirmed public fixture root is independently known in memory before the project declares it. Its dedicated sibling store remains outside the model backup and survives source deletion; restoration checks and preserves its saved policy floor.

The native fixture deliberately uses **profile 3 legacy enrollment**, in-memory Ed25519 signing, and one unchanged policy checkpoint during the edits. It does not measure profile 4 ceremonies, native vaults, human root verification, large policy histories, new revocation traffic or contended account ownership. The timed realization includes global host-store ownership/opening, witness validation and saved-floor observations around the native signed write, plus supplied-resource revalidation and local model durability. Unchanged floor observations do not create a new host witness commit per edit. Independent host-store creation/bootstrap and the two coordinated policy operations are timed in setup, separately from the edit samples. Preparation and signing remain outside the realization timer.

| Elements | Initial input preparation, ms | Initial draft commit, s | Independent host setup, ms | Authority/binding setup, ms |
|---:|---:|---:|---:|---:|
| 100,000 | 4.611 | 0.599 | 13.832 | 19.093 |
| 10,000,000 | 439.661 | 113.048 | 12.606 | 18.771 |

| Elements | Preparation median / p95, ms | Signing median / p95, ms | Coordinated realization median, ms | Coordinated realization p95, ms |
|---:|---:|---:|---:|---:|
| 100,000 | 4.345 / 5.041 | 0.087 / 0.149 | 20.737 | 23.207 |
| 10,000,000 | 4.620 / 6.720 | 0.092 / 0.149 | 22.573 | 29.044 |

| Elements | Coordinated exact retry median, ms | Coordinated exact retry p95, ms | First restored retry with cold authority-policy cache, ms |
|---:|---:|---:|---:|
| 100,000 | 19.197 | 20.977 | 19.548 |
| 10,000,000 | 21.659 | 23.969 | 20.780 |

The first restored retry has an empty **native authority-policy cache**. Restoration and correctness reads already exercised OS/native caches; this does not measure a cold filesystem or device. Exact retries preserve the original realization and the later branch head. The same separately retained host store is used after model recovery.

| Elements | Full model/history verification, s | Backup including verification, s | Restore including verification, s | Canonical backup, MiB |
|---:|---:|---:|---:|---:|
| 100,000 | 1.271 | 1.387 | 1.743 | 19.35 |
| 10,000,000 | 291.618 | 302.766 | 335.073 | 1,775.58 |

| Elements | Native CAS objects | Model database file length, MiB | Restored model file length, MiB | Whole-process peak, MiB | Whole-process elapsed, s |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 202,358 | 32.13 | 32.13 | 68.28 | 8.07 |
| 10,000,000 | 20,003,216 | 4,096.00 | 2,056.00 | 4,155.27 | 1,047.73 |

| Elements | Host database file length, KiB | Host witness file length, bytes | Final host generation | Saved pins | Pending operations |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 68.00 | 2,597 | 6 | 1 | 0 |
| 10,000,000 | 68.00 | 2,597 | 6 | 1 | 0 |

Each run verifies 101 model revisions, 100 signed realizations/descriptors, exactly two retained resources, the original values and all 100 edited values. The model source is closed and removed before restoration; all signed-history, resource, descriptor and retry checks pass afterward. Host file lengths are reported independently and are excluded from the canonical model backup. They are apparent file lengths, not allocated blocks or a complete account-backup measurement. Whole-process peak RSS includes initial construction and maintenance; it is not incremental host-trust memory.

The ten-million-element process uses the disclosed benchmark-only limits of 256 MiB initial replacement data, 25 million maintenance objects, 16 GiB authoritative logical bytes and 3,600 seconds per maintenance operation. Both sizes retain the 64 MiB per-transition scratch allowance and fixed signed-package limits. These are measured opaque storage/API workloads on one Linux workstation, with one run per size and ordinary OS cache state. They do not qualify semantic BIM capacity, view calculation, shared collaboration, account-state disaster recovery, endpoint compromise resistance or physical power-loss behavior.

## Patched host-trust snapshot: full 100k and 10M edit paths

Source: [post-fix host-trust JSON](benchmarks/host-trust-post-fix-2026-10-23.json), matching implementation revision `d46c8f088ebd170ac5fd37996695b69cd12653b1`. The frozen release executable has SHA-256 `421a1d49e5d467a2da1c3aa7b09ceb155ca38db42b390c9cb52f839bc35ceaa8`. Both runs retained the same 35 source hashes throughout measurement. This snapshot includes the protected Unix alias and Windows new-file account-ownership corrections; the timing runs themselves are Linux measurements on ordinary private directory paths.

The **100,000-element run is full**: it includes complete inspection, verified backup, source-deleted independent restore and restored historical retry. The **10,000,000-element run is explicitly edits-only**: it performs the initial load, all 100 signed edits, twenty historical retries, old/current value checks, resource/descriptor/realization reads, native revision transaction/parent-chain point checks, and saved host-floor checks. It skips full graph inspection, backup, restore and restored retry. Skipped phases and global verification counts are JSON `null`, not zero or claimed successful work. The complete 10M maintenance results above remain attributed to the earlier `6ad3327` snapshot; they are not relabeled as patched results.

Both runs use profile 3 legacy enrollment and the independent host coordinator, with the same fully resupplied 1 MiB resource graph, one unchanged policy floor and public in-memory signing fixtures. They do not measure profile 4 ceremonies or protected providers. Preparation/signing remain outside the full coordinated realization timer. The two modes have different whole-process workloads, so their elapsed times and peak memory are not interchangeable maintenance measurements.

| Elements | Mode | Initial draft commit, s | Realization median, ms | Realization p95, ms | Exact retry median, ms | Exact retry p95, ms |
|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | full | 0.591 | 21.444 | 26.794 | 20.291 | 23.153 |
| 10,000,000 | edits-only | 110.647 | 21.559 | 24.042 | 19.829 | 21.454 |

| Elements | Full verification, s | Backup including verification, s | Restore including verification, s | First restored retry, ms |
|---:|---:|---:|---:|---:|
| 100,000 | 1.370 | 1.602 | 1.611 | 19.581 |
| 10,000,000 | Skipped | Skipped | Skipped | Skipped |

| Elements | Mode | Model database file length, MiB | Whole-process peak, MiB | Whole-process elapsed, s | Global native CAS rows inspected |
|---:|---:|---:|---:|---:|---:|
| 100,000 | full | 32.13 | 68.08 | 8.42 | 202,358 |
| 10,000,000 | edits-only | 4,096.00 | 4,154.81 | 115.10 | Not scanned |

All 100 checked realizations, both declared resources, twenty exact retries and the saved policy floor pass in each mode. Each independent host store ends with one pin, generation 6 and no pending operation; its database file length is 68 KiB and its witness length is 2,597 bytes. The full 100k run also checks the restored history/resources and preserves its original retry identity. The first restored retry has a cold native authority-policy cache but already exercised OS/native caches.

The patched 10M whole-process peak includes constructing the large initial model; it is not incremental signing or host-trust memory. Its initial bulk-load quota is 256 MiB, while signed-package limits remain unchanged. No maintenance quota is consumed in edits-only mode. One-run exploratory scope, ordinary OS cache/background activity, opaque values and declared-only resource semantics remain as described above. These final edit-path checks do not qualify patched 10M full maintenance, Windows/macOS performance, physical power loss, shared admission or production BIM capacity.

## Reproduction and budgets

```sh
cargo build --release -p bimv-core --examples --locked
cargo run --release -p bimv-core --example local_scale -- 1000000
cargo run --release -p bimv-core --example maintenance_scale -- 1000000
cargo run --release -p bimv-core --example authority_scale -- 1000000
cargo run --release -p bimv-core --example signed_scale -- 10000000
cargo build --release -p bimv-trust --example host_trust_scale --offline --locked
target/release/examples/host_trust_scale 10000000
target/release/examples/host_trust_scale 10000000 --edits-only
```

These commands run the current checkout. Reproducing an older measurement also requires its recorded implementation snapshot; the older files do not all capture a complete executable/source-file map.

Use a qualified local filesystem with enough capacity for the model, immutable history, independent backup, restored copy, and verification scratch data. A fresh run may differ with hardware, operating-system cache state, concurrent load, history, and source revision. Record those conditions and the executable/source hashes with new results.

Benchmark-specific unsigned bulk-load and maintenance budgets can exceed defaults. They must be disclosed; they do not widen the signed opaque-edit profile's fixed input limits. The ten-million-element signed run requires explicit larger inspection counts because native CAS objects include both element blobs and tree nodes.

`--max-bytes` bounds aggregate authoritative inspection/backup data. The separate `--max-scratch-bytes` controls generated keys plus canonical object bytes in each transient realization-verification overlay; it does not spend a remaining authoritative-data quota. The default overlay budget is 64 MiB, and pending-entry limits still apply. This is not a total RAM cap: allocator/map overhead, fetched inputs, descriptor decoding, policy snapshots, native repository caches, and sequential 16 MiB disk-backed scratch-cache stages have separate costs. Pending-entry limits constrain the number of overlay allocations; the byte allowance is not a total RSS limit. See [inspection budgets](BACKUP-AND-INTEGRITY.md) and [local signed realization](SIGNED-REALIZATION.md).

The evidence supports incremental storage and bounded local cryptographic/evidence workflows for the measured synthetic workloads. Commercial model capacity, long histories, geometry/view performance, mobile/browser durability, network collaboration, and failure behavior require their own [qualification](IMPLEMENTATION.md).

## Initial BIMopen native-record adapter

Source: [adapter JSON](benchmarks/bimopen-adapter-2026-10-23.json), matching implementation `a77c7a1`, native version-2 adapter projection 1 over local drafts. Source hashes were unchanged during build/measurement and were verified against that commit. This is a separate workload from the 10M opaque-store tests.

The dataset contains 100,000 synthetic element envelopes with an `id`, kind `Wall`, and scalar `x`, plus three metadata records. These fixtures satisfy adapter framing checks; they are not complete editor-valid wall objects and contain no geometry. The process imports the initial snapshot, reimports unchanged data, imports one changed element, then loads both retained versions and compares them. It asserts complete historical/current raw-row equality and exactly one changed record/element.

| Elements | Native rows | Initial import, s | Unchanged import, s | One-element edited import, s | Load both versions and diff, s |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 100,003 | 0.794 | 0.663 | 0.698 | 0.923 |

The process peak was 106,192 KiB (103.70 MiB), including retained input snapshots and database caches. The final database apparent length was 33,689,600 bytes (32.13 MiB). Initial import inserted 200,009 immutable objects; the edited import inserted 26. These counts include tree nodes and revisions, not just native records.

All import timings include complete-snapshot validation/projection; one changed element does not make this adapter path proportional to one edit. The load/diff phase reads two full retained snapshots. Native file I/O, geometry/editor regeneration, semantic integration, network exchange and full-history verification/backup/restore are outside the timed workload. One exploratory run does not establish a latency percentile, production capacity or a 10M native-model qualification.

Reproduce with a new destination directory:

```sh
cargo run -p bimv-bimopen --release --example native_record_scale -- new-adapter-repository 100000
```

The harness accepts 1 through 100,000 elements and refuses an existing repository destination. The [adapter guide](BIMOPEN-ADAPTER.md) describes preservation, configurable limits and remaining identity/integration boundaries.

## Persistent local record integration

Source: [local integration JSON](benchmarks/local-integration-2026-10-23.json), matching implementation `de2a5fa`. All 41 recorded build-input hashes were stable during measurement and verified against the signed implementation commit; the executable SHA-256 is retained. This is an explicit unvalidated local workflow, separate from geometry or semantic integration.

The dataset has 100,000 structural MessagePack element fixtures plus three metadata rows, using the same incomplete `id`/kind/`x` fixture shape described above. Three retained source revisions share a base. Both sides edit one element differently, producing one conflict; the alternate side also edits one other element. The workflow opens a separate review branch, inspects, selects our conflict alternative, atomically finalizes, inspects the completed provenance and retries finalization exactly. It asserts the complete candidate and original history, preserves the target until finalization, and confirms both retry receipts.

| Phase | Seconds |
|---|---:|
| Three source imports and branch setup | 2.389 |
| Start integration draft | 1.589 |
| Inspect unresolved draft | 1.573 |
| Persist one conflict choice | 1.662 |
| Finalize target and completion | 2.820 |
| Inspect finalized candidate and provenance | 3.646 |
| Exact historical finalization retry | 2.868 |

Whole-process peak RSS was 189,836 KiB (185.39 MiB), including retained inputs, temporary projections and database caches. Apparent database length was 33,689,600 bytes (32.13 MiB). The final target commit inserted two native immutable CAS objects and the completion commit inserted four; these are stored nodes/blobs/revisions, not counts of changed model elements. Relative to our input, the target changes one raw native element record; the conflict keeps our existing bytes.

Source-preparation timing starts after the synthetic fixtures are constructed. Subsequent phase timings include source snapshot loading/plan derivation and the relevant workspace-history checks. Finalization includes immediate two-phase atomic publication of both branches. Finalized inspection rederives typed closure/candidate/result; exact retry verifies the retained transitions and generated content without rewinding heads.

These operations still process complete snapshots. Repeated individual resolutions therefore repeat model-size work; bounded history replay adds work as decisions accumulate. The timings do not qualify an interactive incremental planner, large-conflict throughput, native file I/O, editor geometry, semantic/reference validation, network exchange, complete backup/restore or physical power loss. This single 100k run supplies no 1M/10M native integration result or extrapolated production capacity.

Reproduce into a new destination:

```sh
cargo run -p bimv-bimopen --release --example local_integration_scale -- new-integration-repository 100000
```

The harness accepts 2 through 100,000 elements. See [local integration](LOCAL-INTEGRATION.md) for conflict choices, typed provenance, fixed limits and the explicit unvalidated-result gate.

## Resumed offline exchange of a native Casa revision

Two separate repositories independently imported the same original 2027
Casa archive and obtained the same base revision. Only the sender imported
the amended archive containing the moved sofa. The portable delta measured
91,947 bytes in 67 chunks. The receiver process stopped after one chunk
while the editor kept the receiving repository open. The editor discovered
the incomplete transfer, refused import, and retained its original branch tip.

A second local receive process downloaded the other 66 chunks in 143.57 ms.
The editor verified and retained the received revision in 273.67 ms.
Reimport resolved to the same received reference and did not update the
working branch. The sender and receiver reported identical native archive
differences: seven modified rows, including one element, and five added
table names. Input file checksums remained identical. These are single Linux
development-build observations using local files. They cover interrupted
transport and exact intake, with integration and network latency outside
the measured operation.

## Local assembly of a Garden checkpoint (2026-12-24)

A complete backup of the imported 2027 Garden sample measured 47,518,183
bytes (45.32 MiB) in 46 transport blocks. The benchmark compared
`e22fe1d` and `c6cd04e` with release builds on Linux 7.0.0-48-generic,
ext4, Intel Core i9-9880H and Rust 1.99.0. Both used the same populated
cache and restored the same bytes. Backup creation and manifest
inspection used explicit 128 MiB object, resource and descriptor limits
because the default backup inspection refused a large object in the sample.
The transport ceiling was 256 MiB with a 120-second owner deadline.

| Assembly state | Baseline min / median / max (ms) | Updated min / median / max (ms) |
|---|---:|---:|
| Fresh assembly and publication | 425.476 / 460.514 / 541.076 | 237.453 / 250.158 / 331.873 |
| Verified reuse of existing assembly | 198.633 / 213.323 / 217.758 | 193.520 / 210.810 / 220.800 |

Median fresh assembly time decreased by 45.7%. The reuse ranges overlap.
One warm-up pair preceded nine measured pairs with alternating implementation
order. Each pair deleted the assembly before each implementation's fresh
run and immediately followed that run with verified reuse in a new process.
The timer covers `Receiver::reconstruct` including file synchronization.
It excludes backup creation, chunk receipt, cache opening, SHA-256 comparison
with the checkpoint after each run, native import and network transfer.
Operating-system caches were left warm. Every output matched checkpoint SHA-256
`773b809be3572cda72167abc7d9c9887a235d15abe596c781274e998ad5264f9`.

Raw samples in milliseconds, in pair order:

| Assembly state | Implementation | Samples |
|---|---|---|
| Fresh | Baseline | 467.957, 431.045, 455.238, 468.942, 460.514, 425.476, 461.275, 453.391, 541.076 |
| Fresh | Updated | 252.838, 237.453, 242.879, 257.256, 248.559, 250.064, 255.964, 250.158, 331.873 |
| Existing | Baseline | 217.758, 198.633, 209.300, 206.853, 217.463, 213.323, 213.840, 216.567, 203.666 |
| Existing | Updated | 203.195, 212.863, 212.181, 212.986, 210.810, 220.800, 193.520, 196.828, 201.170 |

## Offline Garden replica restore (2026-12-24)

A separate run used the 2027 Garden archive with a second working branch
and a local proposal containing one comment. The complete checkpoint was
47,519,906 bytes in 46 blocks. One receive process retained seven blocks
and exited. A new process fetched the other 39 without downloading the
first seven again. The restore rejected both the incomplete cache and a
wrong expected checkpoint before creating a destination. The source
directory was moved away before the offline restore.

The restored repository contained three branches and three revisions.
Branch and discussion responses matched the source, including the two
review events. The re-exported checkpoint matched the original byte for
byte. Exporting the model yielded 1,417 native records, and reimporting
it against the original revision reported an unchanged projection. The
distribution sample retained its original checksum.

| Phase | Wall time (s) |
|---|---:|
| Export source backup | 6.08 |
| Prepare transfer inventory | 5.22 |
| Receive first seven blocks | 1.73 |
| Resume remaining 39 blocks | 10.48 |
| Restore verified replica from cache | 20.45 |
| Re-export restored backup | 6.07 |
| Export restored native model | 5.87 |
| Reimport native model and check for changes | 6.94 |

This is one local Linux development-build run at `5583038`. It includes
CLI startup for each timed phase. The run used 128 MiB object, resource
and descriptor verification limits, a 256 MiB transfer ceiling and a
120-second transfer duration limit. It does not measure network latency,
physical media speed or power-loss durability.

## Complete-history offline exchange

Source: [offline-exchange JSON](benchmarks/offline-exchange-2026-10-23.json), matching implementation `c047d29`. A fresh local-draft model contains 100,000 records with distinct eight-byte values. Two complete replicas make independent edits and explicitly publish one branch observation each. Two A-to-B/B-to-A rounds retain both histories, preserve owned model heads and converge on two stable advertisements. Export/import timers include complete verification, private restored staging and durable publication/atomic union.

| Direction and round | Full export, s | Full import, s |
|---|---:|---:|
| A to B, first | 3.007 | 5.899 |
| B to A, first | 5.020 | 5.156 |
| A to B, second | 4.867 | 4.802 |
| B to A, second | 3.021 | 4.295 |

Preparation takes 3.681 seconds, including the initial model, baseline backup, second replica restoration, independent edits and catalog publications. Whole-process peak RSS is 86,108 KiB (84.09 MiB); total process wall time is 42.17 seconds. Each final replica verifies 200,046 native CAS objects, nine revisions/transactions and four physical refs. Each apparent database length is 33,689,600 bytes (32.13 MiB); the final bundle is 17,809,096 bytes (16.98 MiB). These are distinct logical-model, native-object, reference and physical-file measures.

The final import inserts zero objects, transactions or refs and creates no catalog revision. It still takes 4.295 seconds because this initial transport revalidates complete retained storage. It sends a full payload rather than negotiated missing-content deltas. In the implementation measured for this historical exchange run, catalog-history audit work followed the sum of bounded historical catalog snapshots; its history-work ceiling could precede its current-advertisement ceiling. Later same-head catalog caching and the 10,000-advertisement ceiling are measured separately below. These transfer measurements do not qualify incremental real-time transport or full-history intake/export capacity.

One exploratory synthetic run, ordinary caches, short histories and small payloads do not establish native BIM capacity, geometry/semantic correctness, sender authentication, network synchronization, power-loss durability or 10M exchange performance. The separate two-record smoke run passed. Full source/executable hashes, exact phase reports, verification counts, configured limits and timing boundaries are retained in the JSON.

## Garden bundle import without a payload copy

Two independent Rust 1.99.0 debug builds compared source commits
`d831e93` and `c80c268` on Linux x86-64, Intel Core i9-9880H and ext4.
The input was the same 47,519,996-byte portable bundle containing the
same Garden revision. Each timed CLI import began with a fresh project
replica and empty exchange catalog, with a matching expected checksum
and a 32 MiB object cap. The sender directory was moved before intake.
Runs were interleaved old, new, new, old, old, new. System load and
filesystem cache state were not controlled.

| Build | Import samples (s) | Median (s) |
|---|---|---:|
| Separate payload copy | 30.20, 28.29, 27.70 | 28.29 |
| Bounded reread from the open bundle | 50.74, 43.43, 27.56 | 43.43 |

Complete JSON import results matched for all six runs. For each build,
repository verification passed and a native re-export reimported with
all 1,417 rows unchanged. The original sample checksum was unchanged.

The new path removes a 47,519,538-byte temporary payload file and
its logical write on each import. The elapsed-time median in this
run was worse, while the final pair was nearly equal. This experiment
does not establish the cause of the timing difference or demonstrate
a speedup. Production timing requires a controlled release-build run.

### Release-build repeat

Independent default release builds of `d831e93` and `c80c268` used the
same machine, bundle and fresh-replica procedure. The bundle was read
completely before every timed import. Runs were interleaved old, new,
new, old, new, old, old, new. One-minute system load at import start
ranged from 11.50 to 12.89 on a 16-logical-CPU machine. Load and storage
activity from other processes were not isolated.

| Build | Wall samples (s) | Median wall (s) | Median CPU (s) | Output blocks per run |
|---|---|---:|---:|---:|
| Separate payload copy | 2.816, 2.804, 3.024, 2.768 | 2.810 | 2.615 | 702,240 |
| Bounded reread from the open bundle | 3.060, 2.965, 2.893, 3.183 | 3.013 | 2.546 | 609,424 |

CPU time is child user plus system time. Output blocks use Linux
`getrusage` accounting. The reduction of 92,816 blocks is approximately
47.5 MB at 512 bytes per block and was identical for every run. The
new path used 2.7% less median CPU time and 7.2% more median elapsed
time. Wall-time ranges overlap. The run confirms lower write traffic
and does not demonstrate a wall-time improvement. All eight import
reports were identical, both native round trips preserved 1,417 rows,
and the original sample checksum was unchanged.

## Exact catalog preflight across 80 publications (2026-12-01)

Source: [catalog-preflight JSON](benchmarks/catalog-preflight-2026-12-01.json). This release-mode integration scenario runs the actual `publish` API 80 times on one local repository, growing the catalog to 80 advertisements under `max_history_work = 300`. Each publication preflights the exact tree transition in an abort-only writer transaction before durable publication.

Before the cache change, the full history audit ran on every append: two test-process observations took 1.76 and 1.79 seconds. The bounded process-local catalog cache now advances only after a fresh append whose exact tree delta and prospective alias set were verified. It is tied to an open-handle scope and write generation, invalidates around every native commit, checks the caller's current limits, and uses the existing shared maintenance scratch budget. Reopening forces a cold audit. After the change, two observations took 0.45 and 0.43 seconds with 11,160 and 11,296 KiB peak RSS: about 4.03 times faster for this test, with no meaningful RSS change at this size.

The comparison uses two single-process observations per version on a shared machine; it is not a latency distribution or a 10,000-advertisement test. It measures sequential local publication only and does not establish production exchange capacity, concurrent-writer behavior or real BIM performance. The source and executable were measured from the uncommitted working tree based on `3ea9d93`; hashes are recorded in the report, and the measurements do not match a signed implementation commit.

### Same-head incremental publish follow-up (2026-12-01)

After the catalog-cache measurements above, the ordinary same-head `publish` path was tightened to avoid cloning/scanning the full advertisement and row-key maps, and to check only the incoming tracking reference when the cached alias audit remains valid for the same repository epoch. The stale-base path retains its full candidate and alias validation. The same 80-publication release regression then measured 0.16 and 0.16 seconds, with 11,276 and 11,316 KiB peak RSS. These two observations are about 2.75 times faster than the immediately preceding cached implementation (0.44 seconds mean); they are a follow-up measurement, not an idle-host or 10,000-advertisement qualification. See [the raw follow-up report](benchmarks/catalog-publish-fast-path-2026-12-01.json) for the source and executable hashes, workload and limitations.

### Declared catalog ceiling: 10,000 advertisements (2026-12-01)

The release tests at `c7d7c70d0c05a222b4482cc2167209fdadb52c4d` passed
with 10,000 advertisements for both batch sizes. Each refused the next
publication without advancing the head and recovered the exact expected
map from the reopened repository.

| Observations per publication | Publication loop | Cold reopen and audit | Pagination |
|---:|---:|---:|---:|
| 1 | 222.769 s | 8.095 s | 0.028 s |
| 100 | 13.246 s | 3.729 s | 0.017 s |

Run with `cargo test --locked --offline --release -p bimv-exchange --test
catalog_scale -- --ignored --test-threads=1 --nocapture`. The two tests
ran sequentially in 248.73 s total. Host load was uncontrolled and peak
RSS was not measured. These observations show the end-to-end cost of
each publication strategy on one host. They do not isolate a regression
against older runs or qualify model geometry or network throughput.


A repeat of the batch-size-100 case at `990a627` passed. Publication took
15.279 s, cold reopen and audit 6.925 s, and pagination 0.029 s. The
complete test took 22.45 s. This revision checks each distinct observed
revision once per batch. These two uncontrolled observations do not
establish a throughput improvement.

The ignored release qualification `publishes_the_default_advertisement_ceiling` uses the public `publish` API for 10,000 unique advertisements under the default catalog limits, rejects the 10,001st without moving the catalog head, closes and reopens the repository to force a cold history audit, then reads all 10,000 advertisements through ten bounded pages and compares the complete result with the independently retained expected map. It passed in 27.75 seconds with 221,816 KiB peak process RSS on the same host. This is one synthetic local run; it validates the declared catalog ceiling and cold reopen path for this fixture, but it does not establish a latency distribution, concurrent-writer behavior, real BIM scale, or production performance. See [the raw report](benchmarks/catalog-ceiling-2026-12-01.json) for hashes and boundaries.

A separate Linux x86-64 release run on 2026-12-30 at `142eb64` used
`publishes_the_default_advertisement_ceiling_in_batches`. It published
10,000 observations of the same model head in 100 batches, rejected
the additional advertisement at the default limit, reopened the
repository and checked the complete paginated catalog against the
expected map.

| Operation | Measured time |
|---|---:|
| Publish 100 batches of 100 observations | 6.422 s |
| Cold reopen and history audit | 1.899 s |
| Read and check all pages | 0.025 s |
| Entire test, including fixture setup and teardown | 8.43 s |

Peak process RSS was 69,560 KiB. One-minute load averages at the
start and end were 12.51 and 11.35. This single synthetic run checks
the batch API at the configured ceiling. It does not isolate a speedup
against the earlier run or measure transfer throughput, model object
capacity, or distributed collaboration latency.

The December 24 rerun at `c5752e6ac576251d93511f26df4fac65c3db5f79`
passed the same 10,000-publication test with the new catalog cursor lookup.
It used Rust 1.99.0 release on Linux x86-64 on an Intel Core i9-9880H
(16 logical CPUs), running the test binary directly under GNU time after
building it with `cargo test --release --locked --offline -j 3 -p
bimv-exchange --test catalog_scale --no-run`. The binary SHA-256 was
`71a0bcda57be81a0d23354f8244ee0bfa6e2ebd1c3352738f1e3fef9145406db`.
The harness reported **107.02 s**; GNU time reported **107.03 s** wall time
and **70,336 KiB** peak RSS for the test process. The run rejected
publication 10,001 without moving the catalog head, then reopened the
repository and recovered the exact expected map through ten pages.
The higher elapsed time warrants a controlled comparison before making a
performance claim. This run measures the whole workload, including 10,000
durable writes and a cold history audit, and does not isolate cursor
latency. Host load was uncontrolled; the earlier RSS measurement includes
the Cargo invocation and is not directly comparable.

A follow-up used the same compiler, release profile, test, storage volume
and direct-binary timing on the immediately preceding commit,
`7af48641840e703f35389b182fc8e25d0e9b73ae`. It passed in **101.30 s**
with **70,276 KiB** peak RSS. The binary SHA-256 was
`c17d2d0eb67a3b162effc9c8e8c660847909ef35b18cb6896f33134dc26e50f5`.
The two adjacent revisions differ in the catalog cursor lookup and
documentation. The run without the cursor change also took over 100 s,
so the change cannot explain the entire gap from the December 1 result.
These are sequential single runs without fixed host load. The 5.72 s
difference in harness times does not establish a regression magnitude
or identify a slow phase.

The phase-instrumented release test, based on `c29ec90` with changes
only to the test timer, passed in **115.04 s**. Its 10,000 individual
publications took **110.857 s**, cold reopen plus catalog audit took
**3.836 s**, and reading the ten pages took **0.012 s** after the audit.
The remaining time includes setup, overflow refusal, comparison with the
expected map and cleanup. This single run locates the dominant cost in
the publication loop under these conditions. It does not separate durable
write latency, catalog bookkeeping and other work within each publication.
To repeat it, run the ignored `catalog_scale` test in release with
`--nocapture`.

A Linux syscall profile of the same release test at `d62354d` passed
with `strace -f -c -w -e trace=fsync,fdatasync,syncfs,msync`. Across the
traced process there were **100,048 `fsync` calls** taking **51.563 s**
and **20,031 `fdatasync` calls** taking **6.843 s**, with no errors.
This is about 12 synchronization calls per publication when normalized
by the fixture size, including setup and teardown in the totals.
The traced run took 242.97 s (189.614 s publication, 51.849 s reopen and
audit, 0.057 s pagination). Tracing materially increased the runtime.
The 58.407 s of traced synchronization wall time must not be subtracted
from the untraced run or interpreted as device-only I/O latency. This
profile used the production durability barriers and made no change to
storage behavior.

### Catalog publication in batches of 100

Two sequential release runs used the same executable, built from
`f2b5f0193bd48b0da1a420df96efa06afeed5896` plus the test fixture changes.
The executable SHA-256 was
`867d8c4ff5b151b802fcbbd8980523cd67b04797c4cbfcf155d27017b08e5cde`.
Both runs used default limits, fresh repositories on the same local
filesystem, one fixed model revision and 10,000 synthetic origins.
The 100-observation run went first. GNU time measured each test process
directly, without compilation or syscall tracing.

| Observations per commit | Catalog commits | Publish | Cold reopen and audit | Ten pages | Total | Peak RSS |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 10,000 | 115.370 s | 4.191 s | 0.014 s | 119.96 s | 70,284 KiB |
| 100 | 100 | 10.567 s | 2.006 s | 0.013 s | 12.71 s | 69,316 KiB |

Grouping observations made the publication phase **10.9× faster** and
the complete fixture **9.4× faster** in this pair of runs. Both runs
rejected observation 10,001 without moving the catalog head, then
reopened and verified all 10,000 observations. The grouped workload
retains a single receipt and catalog revision per group. It has a
different history granularity from independent publications. These
are single runs of synthetic local catalog work, with no inference
about typical latency, concurrent publication or model scale.

Reproduce with a new destination directory:

```sh
cargo build --release --locked -p bimv-exchange --example offline_scale
cargo run --release --locked -p bimv-exchange --example offline_scale -- new-exchange-run 100000
```

## Temporary native mutation capture

Source: [native mutation-capture JSON](benchmarks/native-mutation-capture-2026-10-23.json), matching implementation `cf73963`. The same release executable builds distinct 16-byte opaque records at 100k, 1M and **10M**, then applies twenty individually committed single-record edits per run. Every edit checks its retained initial and current value after timing. All authoritative native writes now pass through a temporary sequential mutation spool.

| Records | Initial commit, s | Edit median, ms | Edit p95, ms | Model-layer maximum object reads | Maximum inserted object bytes |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 0.880 | 0.852 | 1.482 | 71 | 4,162 |
| 1,000,000 | 9.431 | 1.351 | 2.262 | 67 | 3,990 |
| 10,000,000 | 137.638 | 2.536 | 7.320 | 95 | 5,674 |

| Records | Initial native CAS objects | Initial canonical object bytes | Apparent database, MiB | Whole-process peak RSS, MiB |
|---:|---:|---:|---:|---:|
| 100,000 | 200,001 | 10,600,101 | 32.13 | 66.77 |
| 1,000,000 | 2,000,001 | 106,000,101 | 514.00 | 635.77 |
| 10,000,000 | 20,000,001 | 1,060,000,101 | 4096.00 | 4153.62 |

The 10M process completes in about 138.72 seconds including input construction, twenty updates, point assertions and temporary-corpus cleanup. Peak memory includes bulk construction and native caches. The object-read counter describes model-tree operations; it excludes recorder beforeimage lookups and native page I/O. Native recording validates bounded table inventory and only captures changed keys; it does not scan all model rows per ordinary edit. This is not a formal worst-case complexity result.

Initial commit timers include temporary capture and flush; small-edit timers include request construction and commit, while value assertions are outside them. The configured recorder ceilings are 50 million events and 8 GiB per stream, with 4,096-byte keys, 1 GiB values and 64 inventory names; caller/profile limits remain independent. Successful commits prove those ceilings were not exceeded. Actual tape counters and peak temporary disk demand are not exposed by this harness.

The spool is flushed and deleted; it is **not an independently durable model/history floor**. The rollback blocker remains open, and future witness persistence must be measured separately. No full graph verification or backup/restore runs in these three cases. Twenty edit samples per size, small opaque values and ordinary caches do not qualify native BIM capacity, geometry, semantic merging, networking, power-loss recovery or production latency. The JSON preserves exact timings, source/executable hashes, limits and a separately tested codec vector; older reports retain their original implementation identities.

```sh
cargo build --release --locked -p bimv-core --example local_scale
cargo run --release --locked -p bimv-core --example local_scale -- 10000000
```

## Protected writes with bounded independent-value hashing (2026-10-24)

The [complete report](benchmarks/parallel-writes-2026-10-24.json) measures sixteen separate release processes from signed implementation `5ad9449` with 187 unchanged Rust/Cargo inputs. Four datasets contain 100k/500k/1M/10M distinct sixteen-byte records; two payload-heavy datasets each contain exactly one GiB of raw values. Every case checks the entire resulting payload and an uncached exact transition outside the protected-commit timer. Persistent identities, semantic write counters and independently framed payload digests agree across each dataset's modes; exact retry inserts nothing and schedules no bulk hashing.

Each row is one observation. The protected-commit timer includes request hashing, value hashing, tree/native mutations and protected redo/floor publication through durable acknowledgment. Other phases, including repository creation and caller payload construction, are outside that timer. GNU whole-process time/CPU and peak RSS include fixture, commit, uncached replay, full oracle and cleanup. Ordinary OS caches, separate fresh replicas and this short history do not establish cold-storage, native BIM, geometry, long-history, power-loss or production-throughput results. Worker counts include the coordinator and describe successful scheduling, not simultaneous CPU overlap or speedup.

| Records | Value bytes | Requested participants | Protected commit s | Whole process s | User CPU s | System CPU s | Peak RSS KiB |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 100,000 | 16 | 1 | 0.982246 | 1.94 | 1.77 | 0.10 | 110,124 |
| 100,000 | 16 | 4 | 0.996875 | 1.95 | 1.82 | 0.10 | 110,288 |
| 500,000 | 16 | 4 | 5.296779 | 11.17 | 10.60 | 0.47 | 508,248 |
| 500,000 | 16 | 1 | 5.300851 | 11.23 | 10.61 | 0.45 | 508,008 |
| 1,000,000 | 16 | 1 | 10.899161 | 23.64 | 22.36 | 1.00 | 1,005,108 |
| 1,000,000 | 16 | 4 | 10.828355 | 23.66 | 22.59 | 1.07 | 1,005,140 |
| 10,000,000 | 16 | 4 | 145.315346 | 404.58 | 356.81 | 48.54 | 7,750,424 |
| 10,000,000 | 16 | 1 | 143.432021 | 397.43 | 348.73 | 46.42 | 7,750,236 |
| 100,000 | 16 | auto | 0.998872 | 1.99 | 1.85 | 0.08 | 110,216 |
| 1,024 | 1,048,576 | 1 | 20.957071 | 44.89 | 39.58 | 3.70 | 4,202,972 |
| 1,024 | 1,048,576 | 2 | 18.542241 | 42.37 | 39.44 | 3.80 | 4,203,248 |
| 1,024 | 1,048,576 | 4 | 17.477680 | 41.31 | 39.63 | 3.72 | 4,204,372 |
| 16,384 | 65,536 | 4 | 19.165569 | 43.44 | 40.28 | 4.41 | 4,214,372 |
| 16,384 | 65,536 | 2 | 19.586945 | 43.73 | 39.83 | 4.61 | 4,214,312 |
| 16,384 | 65,536 | 1 | 22.003591 | 46.26 | 40.05 | 4.43 | 4,214,116 |
| 1,024 | 1,048,576 | auto | 16.960571 | 40.96 | 40.07 | 3.71 | 4,203,348 |

Sixteen-byte serial/four-participant pairs force a zero-byte threshold; the 100k automatic case keeps the default one-MiB threshold and falls back serially because each batch contains at most 4,096 values. Payload-heavy cases keep the default threshold. Automatic selection captures available parallelism, capped at eight. All actual batch and fallback observations are retained below.

| Records | Value bytes | Requested | Threshold bytes | Eligible batches | Parallel-batch values | Parallel-batch bytes | Max participants | Spawn fallbacks |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 100,000 | 16 | 1 | 0 | 0 | 0 | 0 | 0 | 0 |
| 100,000 | 16 | 4 | 0 | 25 | 100,000 | 1,600,000 | 4 | 0 |
| 500,000 | 16 | 4 | 0 | 123 | 500,000 | 8,000,000 | 4 | 0 |
| 500,000 | 16 | 1 | 0 | 0 | 0 | 0 | 0 | 0 |
| 1,000,000 | 16 | 1 | 0 | 0 | 0 | 0 | 0 | 0 |
| 1,000,000 | 16 | 4 | 0 | 245 | 1,000,000 | 16,000,000 | 4 | 0 |
| 10,000,000 | 16 | 4 | 0 | 2,442 | 10,000,000 | 160,000,000 | 4 | 0 |
| 10,000,000 | 16 | 1 | 0 | 0 | 0 | 0 | 0 | 0 |
| 100,000 | 16 | auto | 1,048,576 | 0 | 0 | 0 | 0 | 0 |
| 1,024 | 1,048,576 | 1 | 1,048,576 | 0 | 0 | 0 | 0 | 0 |
| 1,024 | 1,048,576 | 2 | 1,048,576 | 1 | 1,024 | 1,073,741,824 | 2 | 0 |
| 1,024 | 1,048,576 | 4 | 1,048,576 | 1 | 1,024 | 1,073,741,824 | 4 | 0 |
| 16,384 | 65,536 | 4 | 1,048,576 | 4 | 16,384 | 1,073,741,824 | 4 | 0 |
| 16,384 | 65,536 | 2 | 1,048,576 | 4 | 16,384 | 1,073,741,824 | 2 | 0 |
| 16,384 | 65,536 | 1 | 1,048,576 | 0 | 0 | 0 | 0 | 0 |
| 1,024 | 1,048,576 | auto | 1,048,576 | 1 | 1,024 | 1,073,741,824 | 8 | 0 |

Separately timed phases are outside the protected-commit timer. Full payload oracles inspect every row at all sizes, including 10M; the one-revision transition checks do not constitute complete retained-history/backup/recovery qualification.

| Records | Value bytes | Requested | Fixture s | Exact transition s | Retained retry s | Full payload oracle s |
| --- | --- | --- | --- | --- | --- | --- |
| 100,000 | 16 | 1 | 0.004587 | 0.593955 | 0.030490 | 0.277409 |
| 100,000 | 16 | 4 | 0.004570 | 0.607001 | 0.030560 | 0.269421 |
| 500,000 | 16 | 4 | 0.022648 | 3.997498 | 0.156084 | 1.596329 |
| 500,000 | 16 | 1 | 0.022607 | 4.000423 | 0.154669 | 1.660607 |
| 1,000,000 | 16 | 1 | 0.048671 | 8.779366 | 0.339934 | 3.410192 |
| 1,000,000 | 16 | 4 | 0.041118 | 8.900186 | 0.325515 | 3.390728 |
| 10,000,000 | 16 | 4 | 0.456155 | 167.112086 | 3.538357 | 87.032524 |
| 10,000,000 | 16 | 1 | 0.456004 | 162.659223 | 3.461259 | 86.351430 |
| 100,000 | 16 | auto | 0.004656 | 0.626776 | 0.028931 | 0.281129 |
| 1,024 | 1,048,576 | 1 | 0.305830 | 9.392837 | 4.566512 | 9.362862 |
| 1,024 | 1,048,576 | 2 | 0.304697 | 9.395991 | 4.579746 | 9.262782 |
| 1,024 | 1,048,576 | 4 | 0.302134 | 9.433298 | 4.560540 | 9.218937 |
| 16,384 | 65,536 | 4 | 0.301606 | 9.642204 | 4.610748 | 9.304714 |
| 16,384 | 65,536 | 2 | 0.313912 | 9.560797 | 4.554892 | 9.323617 |
| 16,384 | 65,536 | 1 | 0.304646 | 9.590989 | 4.546009 | 9.410273 |
| 1,024 | 1,048,576 | auto | 0.318790 | 9.457830 | 4.640473 | 9.281123 |

Peak RSS is a whole-process high-water mark and includes the request and independent replay structures; it is neither isolated worker overhead nor a managed-cache limit. No default-policy change or generalized speedup is inferred from these observations.

## Recognized native-reference inspection through ten million saved objects

The [raw reference measurements](benchmarks/native-references-2026-10-24.json) match signed implementation `92533eaba05a61cbd9dbcbadcdae8938482f6b9a` and 201 verified Rust/Cargo inputs. One release binary runs four separate native processes serially on Linux x86_64 with Rust 1.99.0 and Intel(R) Core(TM) i9-9880H CPU @ 2.30GHz. Every case completes with all nodes, every recognized reference occurrence, every reverse-reference ID and all native raw bytes checked. A separate streaming Python oracle independently regenerates all ordered node/edge/reverse and payload commitments after each native process, outside its timings. Source, binary and both driver hashes remain fixed. All raw samples, counters, source hashes, quota configurations and separate stage times are retained in the report.

`N` includes four anchors: two Level, one WallType and one OpeningType. The remaining objects form equal contiguous Wall and Opening cohorts. Every Wall references the type and both levels; every Opening references its type and corresponding Wall. The header pins `[5, 5, N]`, retaining duplicate occurrences. One one-MiB opaque resource and three metadata rows produce `N + 4` raw rows and `5 * (N - 4) / 2 + 3` recognized occurrences. Ordinary numeric fields deliberately create no inferred edges. These minimal reference-shaped envelopes are synthetic archive-valid fixtures, not editor-loadable buildings or geometry qualification. Every summary retains `complete_reference_coverage: false` and `semantically_validated: false`.

Full audit times include the existing complete validation plus graph construction, checking and ordering. The portable path also computes the native snapshot commitment; the revision path binds a complete pinned revision. A new native handle is measured separately from a second full audit on the same handle; both rebuild the graph. Neither denotes cold OS/storage caches or an incrementally maintained reverse index. Graph-oracle and payload-oracle timers are separate.

| Saved objects | Recognized occurrences | Portable audit s | New-handle native audit s | Same-handle native audit s | Charged graph MiB |
| --- | --- | --- | --- | --- | --- |
| 100,000 | 249,993 | 0.428830 | 0.843152 | 0.833728 | 24.557 |
| 500,000 | 1,249,993 | 2.186069 | 4.575313 | 4.560806 | 122.785 |
| 1,000,000 | 2,499,993 | 4.388593 | 9.690961 | 9.395114 | 245.571 |
| 10,000,000 | 24,999,993 | 43.752723 | 133.246040 | 135.470470 | 2455.711 |

Graph allowances are explicit per case: `N` elements, exactly the expected occurrence count, zero diagnostic samples and `512 * N + 64 MiB` logical staging. Parser limits are `2048 * N` nodes, `16384 * N` bytes/work and depth 64. Native raw-record limits are `N + 4` rows, one MiB per row and `256 * N + 1 MiB + 4096` total raw bytes. All other bounds are included verbatim in the raw report. Charged graph bytes exclude BTreeMap node overhead, allocator slack, vector spare capacity, native validator identities, caller snapshots and core caches; they are not RSS.

Initial import creates one model revision; the exact retained retry inserts no objects. Complete payload preservation is checked before and after native storage. The native payload-oracle timer includes full loading/validation, expected-byte regeneration and hashing. Whole native-process time/RSS also includes setup, import/retry, three audit/graph-oracle passes, both payload checks and quota probes. It excludes the later Python oracle process. It does not represent isolated graph memory, steady-state editing, long retained history, recovery or backup cost.

| Saved objects | Initial import s | Retained import retry s | Native full payload oracle s | Whole native process s | Whole native peak RSS KiB |
| --- | --- | --- | --- | --- | --- |
| 100,000 | 1.534116 | 0.260948 | 0.628827 | 5.45 | 167,476 |
| 500,000 | 7.674636 | 1.456399 | 3.605889 | 27.48 | 702,820 |
| 1,000,000 | 15.425331 | 2.959369 | 7.936057 | 56.36 | 1,388,748 |
| 10,000,000 | 213.666176 | 33.386088 | 122.359221 | 747.48 | 10,065,188 |

The following quantiles describe only 101 mixed-target lookups plus JSON serialization of at most 64 dependent occurrences on an already checked graph, with no native reads. Targets cycle through IDs `1, 2, 3, 4, 5, N, N + 1`; the first three have 15 observations each, the rest 14. They mix concentrated incoming references and tiny/empty results; these are not per-target quantiles, full-fanout report timings or full-audit percentiles. The complete reverse-reference oracle separately checks every ID from 1 through `N + 1`.

| Saved objects | First ms | Mixed p50 ms | Mixed p95 ms | Mixed p99 ms | Maximum ms |
| --- | --- | --- | --- | --- | --- |
| 100,000 | 0.051509 | 0.036661 | 0.069041 | 0.086616 | 0.099697 |
| 500,000 | 0.073945 | 0.041547 | 0.093990 | 0.118277 | 0.136966 |
| 1,000,000 | 0.081214 | 0.046494 | 0.083959 | 0.111112 | 0.119629 |
| 10,000,000 | 0.179682 | 0.068198 | 0.103084 | 0.159744 | 0.179682 |

Unchanged default limits are probed separately. A refusal returns no successful partial graph. A successful default probe would include a complete graph oracle inside that probe timer. A second explicit zero-edge-cap probe refuses at every size. Both paths preserve the original head, root and storage witness; no default or production policy is widened by this measurement.

| Saved objects | Unmodified-default native probe | Default probe s | Zero-edge refusal s |
| --- | --- | --- | --- |
| 100,000 | refused: MessagePack navigation work | 0.301840 | 0.000156 |
| 500,000 | refused: MessagePack navigation work | 0.328338 | 0.000208 |
| 1,000,000 | refused: MessagePack navigation work | 0.343131 | 0.000168 |
| 10,000,000 | refused: MessagePack navigation work | 0.964898 | 0.000291 |

One raw observation per full audit and ordinary OS caching do not establish full-audit percentiles, sustained throughput or another platform's runtime behavior. Complete resource/reference/identity semantics, geometry, edited conflict consequences, maintained incremental indexes, editor integration, network collaboration and long-history/platform/power-loss qualification remain open.

## Incremental recognized-reference index through ten million saved objects

The [raw index qualification](benchmarks/native-reference-index-2026-10-24.json) matches signed implementation `fa3a25aaaf801841408706fdcf570fb2e0367610` and 220 unchanged Rust/Cargo inputs. Four separate release native processes run serially at 100k, 500k, 1M and 10M synthetic saved objects. One binary, the full source inventory and all three measurement/verifier scripts remain fixed. Raw counters, configured bounds, complete stage timings, source/binary/tool hashes, hardware and process evidence remain in the report.

`N` includes two Level anchors, a WallType and an OpeningType; equal contiguous Wall/Opening cohorts produce `5 * (N - 4) / 2 + 3` recognized occurrences, including header pins `[5, 5, N]`. Three metadata rows and a one-MiB opaque resource produce `N + 4` raw rows. These minimal named envelopes are native-archive-valid synthetic reference fixtures, not editor-loadable buildings or geometry qualification. Both completeness/semantic flags remain false. The baseline canonical revision and root match the historical full-reference fixture at every size; this is identity continuity, not a timing comparison.

Opening includes complete native baseline validation plus a second pinned complete index-building traversal. The unmodified-default probe, a separately opened zero-affected-edge probe and the main configured opening are distinct operations. A new index is not a cold OS/storage cache. Raised native/parser/index/build/update/pending allowances are explicit per case; defaults are not widened. Zero affected-edge preparation refuses before publication and preserves the original head, witness, cursor, summary and pending usage.

| Saved objects | Initial import s | Unmodified-default opening | Default probe s | Quota-probe opening s | Main configured opening s |
| --- | --- | --- | --- | --- | --- |
| 100,000 | 1.532335 | refused: MessagePack navigation work | 0.868185 | 1.763177 | 1.767923 |
| 500,000 | 7.990785 | refused: MessagePack navigation work | 3.107451 | 9.905144 | 9.591863 |
| 1,000,000 | 16.034726 | refused: record count | 5.271587 | 20.591346 | 20.024699 |
| 10,000,000 | 223.638710 | refused: record count | 12.149135 | 375.486811 | 368.167447 |

Five acknowledged edits follow the baseline: `hot_raw` changes only an ordinary integer on the heavily referenced Level 1; `outgoing_host` reroutes the first Opening from Wall 5 to Wall 6; `placement` moves Level 1 from Element to View under the same local ID; `wrong_kind` replaces that node with DraftingView; `deleted` removes it. The latter two reclassify unchanged incoming references, with `(N - 4) / 2` wrong-kind or missing occurrences respectively. No unchanged record is inferred valid from a diagnostic report.

Preview timers include bounded point reads to obtain exact preimages and construct the request. Preparation includes native validation and staged index work. Commit timers cover actual protected native model publication and the in-memory root swap. Complete state oracles and previews are outside preparation/commit timers. Earlier scans warm later operations; each cell is one raw observation, not a latency percentile or live editor measurement.

| Saved objects | Update | Preview ms | Preparation ms | Protected commit ms |
| --- | --- | --- | --- | --- |
| 100,000 | hot_raw | 0.424446 | 0.784598 | 26.178366 |
| 100,000 | outgoing_host | 0.434688 | 0.798451 | 25.276176 |
| 100,000 | placement | 0.763944 | 0.944013 | 25.780727 |
| 100,000 | wrong_kind | 0.587294 | 23.557438 | 9.210375 |
| 100,000 | deleted | 0.415546 | 24.258784 | 8.369826 |
| 500,000 | hot_raw | 0.388514 | 0.807124 | 22.476602 |
| 500,000 | outgoing_host | 0.445111 | 0.781712 | 21.599425 |
| 500,000 | placement | 1.168397 | 0.818349 | 24.484389 |
| 500,000 | wrong_kind | 0.392013 | 123.530850 | 25.238757 |
| 500,000 | deleted | 0.391650 | 118.751153 | 20.773417 |
| 1,000,000 | hot_raw | 0.427841 | 0.811447 | 10.983812 |
| 1,000,000 | outgoing_host | 0.414531 | 0.849812 | 26.733671 |
| 1,000,000 | placement | 0.861441 | 0.821674 | 28.403955 |
| 1,000,000 | wrong_kind | 0.476079 | 247.639076 | 22.609965 |
| 1,000,000 | deleted | 0.483027 | 238.057114 | 8.198685 |
| 10,000,000 | hot_raw | 0.630702 | 1.386756 | 23.155765 |
| 10,000,000 | outgoing_host | 0.506686 | 1.029940 | 28.844566 |
| 10,000,000 | placement | 0.984835 | 0.878241 | 31.070301 |
| 10,000,000 | wrong_kind | 0.564442 | 3146.990123 | 25.761449 |
| 10,000,000 | deleted | 0.493194 | 3095.508556 | 26.764204 |

Counters describe actual work, not unique dependencies, RAM or latency. Equal target presence/kind avoids unchanged incoming-neighborhood visits; kind/removal edits visit both old and new incoming neighborhoods. Tree path copies and newly admitted facts are charged separately from retained logical storage. Caller inputs, allocator/Arc overhead, spare capacity, caches and RSS remain separate.

| Saved objects | Update | Parsed records | Edge visits | Copied tree nodes | Charged update bytes |
| --- | --- | --- | --- | --- | --- |
| 100,000 | hot_raw | 1 | 0 | 69 | 4,511 |
| 100,000 | outgoing_host | 1 | 8 | 139 | 10,731 |
| 100,000 | placement | 1 | 0 | 69 | 4,543 |
| 100,000 | wrong_kind | 1 | 99,996 | 69 | 4,498 |
| 100,000 | deleted | 0 | 99,996 | 32 | 1,971 |
| 500,000 | hot_raw | 1 | 0 | 75 | 4,834 |
| 500,000 | outgoing_host | 1 | 8 | 158 | 12,179 |
| 500,000 | placement | 1 | 0 | 78 | 5,101 |
| 500,000 | wrong_kind | 1 | 499,996 | 77 | 4,978 |
| 500,000 | deleted | 0 | 499,996 | 36 | 2,211 |
| 1,000,000 | hot_raw | 1 | 0 | 79 | 5,074 |
| 1,000,000 | outgoing_host | 1 | 8 | 167 | 12,859 |
| 1,000,000 | placement | 1 | 0 | 82 | 5,341 |
| 1,000,000 | wrong_kind | 1 | 999,996 | 81 | 5,218 |
| 1,000,000 | deleted | 0 | 999,996 | 38 | 2,331 |
| 10,000,000 | hot_raw | 1 | 0 | 94 | 5,975 |
| 10,000,000 | outgoing_host | 1 | 8 | 191 | 14,683 |
| 10,000,000 | placement | 1 | 0 | 94 | 6,013 |
| 10,000,000 | wrong_kind | 1 | 9,999,996 | 94 | 5,962 |
| 10,000,000 | deleted | 0 | 9,999,996 | 46 | 2,811 |

All six acknowledged states receive complete streaming checks of every native raw row, every node, every recognized occurrence and every direct reverse ID from 1 through `N + 1`. Native raw checks bind the exact project/projection/manifest and finite expected key set plus cardinality. The modular row-SHA256 sum is diagnostic evidence, not a general membership or authentication proof. A separate Python audit independently regenerates four distinct node sets and two distinct edge/reverse sets, reusing identical expected content between states. It derives six exact raw bags from one complete generated baseline and five algebraically checked row deltas. All six native scans must match their correctly associated state, revision, root and request; all five small request fingerprints and linear revision IDs are independently reconstructed. Nineteen miniature report-tamper probes were refused before qualification.

| Saved objects | State | Indexed nodes | Occurrences | Missing | Wrong kind | Complete index oracle s | Complete native payload oracle s |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 100,000 | baseline | 100,000 | 249,993 | 0 | 0 | 0.195934 | 0.515922 |
| 100,000 | hot_raw | 100,000 | 249,993 | 0 | 0 | 0.186907 | 0.501164 |
| 100,000 | outgoing_host | 100,000 | 249,993 | 0 | 0 | 0.191559 | 0.513036 |
| 100,000 | placement | 100,000 | 249,993 | 0 | 0 | 0.190542 | 0.497953 |
| 100,000 | wrong_kind | 100,000 | 249,993 | 0 | 49,998 | 0.193533 | 0.521293 |
| 100,000 | deleted | 99,999 | 249,993 | 49,998 | 0 | 0.196469 | 0.501304 |
| 500,000 | baseline | 500,000 | 1,249,993 | 0 | 0 | 0.973229 | 2.884543 |
| 500,000 | hot_raw | 500,000 | 1,249,993 | 0 | 0 | 0.971669 | 2.785963 |
| 500,000 | outgoing_host | 500,000 | 1,249,993 | 0 | 0 | 1.005710 | 2.753169 |
| 500,000 | placement | 500,000 | 1,249,993 | 0 | 0 | 1.008594 | 2.787795 |
| 500,000 | wrong_kind | 500,000 | 1,249,993 | 0 | 249,998 | 1.008123 | 2.792924 |
| 500,000 | deleted | 499,999 | 1,249,993 | 249,998 | 0 | 1.022448 | 2.822698 |
| 1,000,000 | baseline | 1,000,000 | 2,499,993 | 0 | 0 | 2.062292 | 6.285514 |
| 1,000,000 | hot_raw | 1,000,000 | 2,499,993 | 0 | 0 | 2.208214 | 6.297884 |
| 1,000,000 | outgoing_host | 1,000,000 | 2,499,993 | 0 | 0 | 2.268887 | 6.210668 |
| 1,000,000 | placement | 1,000,000 | 2,499,993 | 0 | 0 | 2.211796 | 5.866161 |
| 1,000,000 | wrong_kind | 1,000,000 | 2,499,993 | 0 | 499,998 | 1.992570 | 5.682055 |
| 1,000,000 | deleted | 999,999 | 2,499,993 | 499,998 | 0 | 2.110319 | 6.109544 |
| 10,000,000 | baseline | 10,000,000 | 24,999,993 | 0 | 0 | 22.426077 | 130.281804 |
| 10,000,000 | hot_raw | 10,000,000 | 24,999,993 | 0 | 0 | 22.775056 | 125.718492 |
| 10,000,000 | outgoing_host | 10,000,000 | 24,999,993 | 0 | 0 | 22.615977 | 123.544564 |
| 10,000,000 | placement | 10,000,000 | 24,999,993 | 0 | 0 | 21.955802 | 122.706949 |
| 10,000,000 | wrong_kind | 10,000,000 | 24,999,993 | 0 | 4,999,998 | 21.959727 | 122.412334 |
| 10,000,000 | deleted | 9,999,999 | 24,999,993 | 4,999,998 | 0 | 22.318018 | 121.333994 |

The historical first successful token is retried only after all later ACKs and returns its original revision without rewinding the index/cursor. After a successful commit its staged old patch is consumed; the retained token keeps its canonical request and outstanding reservations. This short six-revision path does not constitute separate final all-history maintenance, backup, recovery or network qualification.

| Saved objects | Whole native process s | Whole native peak RSS KiB | Late exact retry s |
| --- | --- | --- | --- |
| 100,000 | 10.53 | 190,804 | 0.000611 |
| 500,000 | 54.92 | 942,748 | 0.000551 |
| 1,000,000 | 114.13 | 1,872,880 | 0.000627 |
| 10,000,000 | 1893.17 | 14,836,532 | 0.000816 |

Whole-process RSS includes fixture/import/native caches, sequential default/quota/main openings, staged roots during preparation, the retained first successful token/request/reservations and complete streaming native oracles. It excludes release compilation and the later separate Python audit. It is not isolated index overhead, steady-state memory or sustained production capacity. Comparison/rebase index adoption, automatic following, complete resource/dependency semantics, geometry, editor integration and broader reliability/platform/power-loss qualification remain unfinished. Historical measurements retain their named source and scope.


## Single-traversal recognized-reference index through ten million saved objects

The [raw index qualification](benchmarks/native-reference-index-one-pass-2026-10-24.json) matches signed implementation `668f0b7485c581f9ccff1d5b71091e1a4fd9c364` and 222 unchanged Rust/Cargo inputs. Four separate release native processes run serially at 100k, 500k, 1M and 10M synthetic saved objects. One binary, the full source inventory and all three measurement/verifier scripts remain fixed. Raw counters, configured bounds, complete stage timings, source/binary/tool hashes, hardware and process evidence remain in the report. The signed source checkout, target, temporary files and evidence are isolated from main-worktree changes; only the offline dependency cache is reused. Lightweight editing/review may continue in the main worktree, with no concurrent builds, tests or heavy CPU/IO workloads during native measurements. OS/disk caches remain shared. Inherited Cargo configuration and compiler-wrapper hashes are recorded: eight compiler jobs, compiler/linker affinity on CPUs 0–7, and the configured Cargo test runner. Native cases invoke the absolute executable directly, bypassing the Cargo runner; their inherited runtime CPU affinity is recorded separately. No global configuration is changed.

`N` includes two Level anchors, a WallType and an OpeningType; equal contiguous Wall/Opening cohorts produce `5 * (N - 4) / 2 + 3` recognized occurrences, including header pins `[5, 5, N]`. Three metadata rows and a one-MiB opaque resource produce `N + 4` raw rows. These minimal named envelopes are native-archive-valid synthetic reference fixtures, not editor-loadable buildings or geometry qualification. Both completeness/semantic flags remain false. The baseline canonical revision and root match the historical full-reference fixture, and all six state revisions/roots match the preceding two-pass maintained-index workload at every size. This establishes content identity continuity; timings remain individual raw observations on the shared workstation.

Opening includes one complete pinned native validation traversal with provisional reference-index construction. Native validation and reference parsing remain separate; initial staging, sorting and tree construction are included. The unmodified-default probe, a separately opened zero-affected-edge probe and the main configured opening are distinct operations. A new index is not a cold OS/storage cache. Raised native/parser/index/build/update/pending allowances are explicit per case; defaults are not widened. Zero affected-edge preparation refuses before publication and preserves the original head, witness, cursor, summary and pending usage.

| Saved objects | Initial import s | Unmodified-default opening | Default probe s | Quota-probe opening s | Main configured opening s |
| --- | --- | --- | --- | --- | --- |
| 100,000 | 1.514688 | refused: MessagePack navigation work | 0.729098 | 1.313833 | 1.296601 |
| 500,000 | 7.925774 | refused: MessagePack navigation work | 2.731867 | 7.460097 | 7.579052 |
| 1,000,000 | 17.068830 | refused: record count | 5.940712 | 15.584343 | 14.643701 |
| 10,000,000 | 225.051900 | refused: record count | 12.724330 | 250.359842 | 247.749836 |

Five acknowledged edits follow the baseline: `hot_raw` changes only an ordinary integer on the heavily referenced Level 1; `outgoing_host` reroutes the first Opening from Wall 5 to Wall 6; `placement` moves Level 1 from Element to View under the same local ID; `wrong_kind` replaces that node with DraftingView; `deleted` removes it. The latter two reclassify unchanged incoming references, with `(N - 4) / 2` wrong-kind or missing occurrences respectively. No unchanged record is inferred valid from a diagnostic report.

Preview timers include bounded point reads to obtain exact preimages and construct the request. Preparation includes native validation and staged index work. Commit timers cover actual protected native model publication and the in-memory root swap. Complete state oracles and previews are outside preparation/commit timers. Earlier scans warm later operations; each cell is one raw observation, not a latency percentile or live editor measurement.

| Saved objects | Update | Preview ms | Preparation ms | Protected commit ms |
| --- | --- | --- | --- | --- |
| 100,000 | hot_raw | 0.413985 | 0.773444 | 10.023721 |
| 100,000 | outgoing_host | 0.413912 | 0.770799 | 22.437233 |
| 100,000 | placement | 1.521544 | 1.570228 | 23.332598 |
| 100,000 | wrong_kind | 0.417586 | 25.010967 | 22.674058 |
| 100,000 | deleted | 0.388832 | 24.507688 | 22.351466 |
| 500,000 | hot_raw | 0.513240 | 0.841790 | 22.905457 |
| 500,000 | outgoing_host | 0.493902 | 0.953396 | 22.919227 |
| 500,000 | placement | 0.852815 | 0.912134 | 24.412275 |
| 500,000 | wrong_kind | 0.406431 | 116.703715 | 22.405885 |
| 500,000 | deleted | 0.706061 | 146.609746 | 21.101135 |
| 1,000,000 | hot_raw | 0.528536 | 0.929960 | 23.139312 |
| 1,000,000 | outgoing_host | 0.520800 | 0.845837 | 23.289568 |
| 1,000,000 | placement | 0.883745 | 0.845300 | 11.865024 |
| 1,000,000 | wrong_kind | 0.419126 | 264.080141 | 10.439741 |
| 1,000,000 | deleted | 0.424818 | 270.867058 | 8.577479 |
| 10,000,000 | hot_raw | 0.504134 | 1.077135 | 26.325068 |
| 10,000,000 | outgoing_host | 0.702634 | 1.420172 | 26.767161 |
| 10,000,000 | placement | 1.358113 | 1.047841 | 25.162491 |
| 10,000,000 | wrong_kind | 0.707100 | 3178.907863 | 12.091078 |
| 10,000,000 | deleted | 0.543747 | 3262.019687 | 21.825769 |

Counters describe actual work, not unique dependencies, RAM or latency. Equal target presence/kind avoids unchanged incoming-neighborhood visits; kind/removal edits visit both old and new incoming neighborhoods. Tree path copies and newly admitted facts are charged separately from retained logical storage. Caller inputs, allocator/Arc overhead, spare capacity, caches and RSS remain separate.

| Saved objects | Update | Parsed records | Edge visits | Copied tree nodes | Charged update bytes |
| --- | --- | --- | --- | --- | --- |
| 100,000 | hot_raw | 1 | 0 | 69 | 4,511 |
| 100,000 | outgoing_host | 1 | 8 | 139 | 10,731 |
| 100,000 | placement | 1 | 0 | 69 | 4,543 |
| 100,000 | wrong_kind | 1 | 99,996 | 69 | 4,498 |
| 100,000 | deleted | 0 | 99,996 | 32 | 1,971 |
| 500,000 | hot_raw | 1 | 0 | 75 | 4,834 |
| 500,000 | outgoing_host | 1 | 8 | 158 | 12,179 |
| 500,000 | placement | 1 | 0 | 78 | 5,101 |
| 500,000 | wrong_kind | 1 | 499,996 | 77 | 4,978 |
| 500,000 | deleted | 0 | 499,996 | 36 | 2,211 |
| 1,000,000 | hot_raw | 1 | 0 | 79 | 5,074 |
| 1,000,000 | outgoing_host | 1 | 8 | 167 | 12,859 |
| 1,000,000 | placement | 1 | 0 | 82 | 5,341 |
| 1,000,000 | wrong_kind | 1 | 999,996 | 81 | 5,218 |
| 1,000,000 | deleted | 0 | 999,996 | 38 | 2,331 |
| 10,000,000 | hot_raw | 1 | 0 | 94 | 5,975 |
| 10,000,000 | outgoing_host | 1 | 8 | 191 | 14,683 |
| 10,000,000 | placement | 1 | 0 | 94 | 6,013 |
| 10,000,000 | wrong_kind | 1 | 9,999,996 | 94 | 5,962 |
| 10,000,000 | deleted | 0 | 9,999,996 | 46 | 2,811 |

All six acknowledged states receive complete streaming checks of every native raw row, every node, every recognized occurrence and every direct reverse ID from 1 through `N + 1`. Native raw checks bind the exact project/projection/manifest and finite expected key set plus cardinality. The modular row-SHA256 sum is diagnostic evidence, not a general membership or authentication proof. A separate Python audit independently regenerates four distinct node sets and two distinct edge/reverse sets, reusing identical expected content between states. It derives six exact raw bags from one complete generated baseline and five algebraically checked row deltas. All six native scans must match their correctly associated state, revision, root and request; all five small request fingerprints and linear revision IDs are independently reconstructed. Twenty miniature report-tamper probes were refused before qualification.

| Saved objects | State | Indexed nodes | Occurrences | Missing | Wrong kind | Complete index oracle s | Complete native payload oracle s |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 100,000 | baseline | 100,000 | 249,993 | 0 | 0 | 0.187890 | 0.495155 |
| 100,000 | hot_raw | 100,000 | 249,993 | 0 | 0 | 0.190074 | 0.501920 |
| 100,000 | outgoing_host | 100,000 | 249,993 | 0 | 0 | 0.187332 | 0.551802 |
| 100,000 | placement | 100,000 | 249,993 | 0 | 0 | 0.212567 | 0.495347 |
| 100,000 | wrong_kind | 100,000 | 249,993 | 0 | 49,998 | 0.215857 | 0.550045 |
| 100,000 | deleted | 99,999 | 249,993 | 49,998 | 0 | 0.191698 | 0.514106 |
| 500,000 | baseline | 500,000 | 1,249,993 | 0 | 0 | 1.013173 | 2.910233 |
| 500,000 | hot_raw | 500,000 | 1,249,993 | 0 | 0 | 1.029177 | 2.898612 |
| 500,000 | outgoing_host | 500,000 | 1,249,993 | 0 | 0 | 1.049261 | 2.808139 |
| 500,000 | placement | 500,000 | 1,249,993 | 0 | 0 | 1.007331 | 2.881956 |
| 500,000 | wrong_kind | 500,000 | 1,249,993 | 0 | 249,998 | 1.076595 | 2.951544 |
| 500,000 | deleted | 499,999 | 1,249,993 | 249,998 | 0 | 1.030925 | 2.867953 |
| 1,000,000 | baseline | 1,000,000 | 2,499,993 | 0 | 0 | 2.044480 | 5.837235 |
| 1,000,000 | hot_raw | 1,000,000 | 2,499,993 | 0 | 0 | 2.135617 | 6.138035 |
| 1,000,000 | outgoing_host | 1,000,000 | 2,499,993 | 0 | 0 | 2.249555 | 5.998231 |
| 1,000,000 | placement | 1,000,000 | 2,499,993 | 0 | 0 | 2.070185 | 5.805339 |
| 1,000,000 | wrong_kind | 1,000,000 | 2,499,993 | 0 | 499,998 | 2.084822 | 6.066222 |
| 1,000,000 | deleted | 999,999 | 2,499,993 | 499,998 | 0 | 2.198801 | 5.854729 |
| 10,000,000 | baseline | 10,000,000 | 24,999,993 | 0 | 0 | 22.751195 | 131.131728 |
| 10,000,000 | hot_raw | 10,000,000 | 24,999,993 | 0 | 0 | 22.695317 | 133.025219 |
| 10,000,000 | outgoing_host | 10,000,000 | 24,999,993 | 0 | 0 | 23.803986 | 134.672618 |
| 10,000,000 | placement | 10,000,000 | 24,999,993 | 0 | 0 | 23.016302 | 129.698370 |
| 10,000,000 | wrong_kind | 10,000,000 | 24,999,993 | 0 | 4,999,998 | 22.093042 | 126.687751 |
| 10,000,000 | deleted | 9,999,999 | 24,999,993 | 4,999,998 | 0 | 23.128286 | 128.478050 |

The historical first successful token is retried only after all later ACKs and returns its original revision without rewinding the index/cursor. After a successful commit its staged old patch is consumed; the retained token keeps its canonical request and outstanding reservations. This short six-revision path does not constitute separate final all-history maintenance, backup, recovery or network qualification.

| Saved objects | Whole native process s | Whole native peak RSS KiB | Late exact retry s |
| --- | --- | --- | --- |
| 100,000 | 9.54 | 190,780 | 0.000540 |
| 500,000 | 50.80 | 942,828 | 0.000597 |
| 1,000,000 | 104.67 | 1,873,040 | 0.000632 |
| 10,000,000 | 1693.03 | 14,836,348 | 0.000901 |

Whole-process RSS includes fixture/import/native caches, sequential default/quota/main openings, staged roots during preparation, the retained first successful token/request/reservations and complete streaming native oracles. It excludes release compilation and the later separate Python audit. It is not isolated index overhead, steady-state memory or sustained production capacity. Comparison/rebase index adoption, automatic following, complete resource/dependency semantics, geometry, editor integration and broader reliability/platform/power-loss qualification remain unfinished. Historical measurements retain their named source and scope.


This report describes the exact measured implementation named above. Later indexed comparison/adoption and mapped-candidate rebase APIs are documented separately in [the index guide](INCREMENTAL-REFERENCE-INDEX.md) and [native rebase guide](NATIVE-REBASE.md); their delivery does not extend this measurement scope.


## Native 2027 archive staging (2026-12-02)

The fixture contains 100,000 opaque native element rows of 1,024 bytes each.
The second archive adds one row, removes one row and changes one payload.
The two CLI builds ran sequentially against fresh repositories using their
default limits. Every timed call includes normal durable acknowledgement.
This was one debug-build sample per operation on Linux x86-64, an Intel Core
i9-9880H and ext4. Filesystem caches and host load were uncontrolled.

| Operation | Previous elapsed | Staged elapsed | Previous peak RSS | Staged peak RSS |
|---|---:|---:|---:|---:|
| First import | 56.54 s | 80.30 s | 373.6 MiB | 270.4 MiB |
| Update | 32.91 s | 56.04 s | 343.2 MiB | 266.1 MiB |

Staging lowered peak process RSS for this fixture by 27.6% at initial import
and 22.5% at update. Both measured operations took longer. Both builds
produced the same revision IDs, reported the same three row changes and
exported matching native table inventories and row bytes. The input files
retained their original hashes. The scan still reads the complete input.
This sample does not qualify release latency, native editor interaction, or
larger projects. [Raw observations](benchmarks/native-2027-archive-staging-2026-12-02.json)


### Indexed replacement with a smaller payload spool (2026-12-02)

The follow-up reused the 100,000-element fixture and created one fresh
branch at the same predecessor on each of two copies of the completed
repository. Both copies already retained the previous update on their original
branch. The debug runs used normal durable acknowledgement and uncontrolled
filesystem caches and host load. Each row is a single observation.

| Update path | Elapsed | Peak process RSS |
|---|---:|---:|
| Complete payload spool | 116.40 s | 265.0 MiB |
| Indexed source prototype | 136.22 s | 261.3 MiB |

Both produced the same revision and exactly one addition, one removal and one
modification. Independent readers checked the exact table inventory and all
100,003 native rows in both exports. The indexed path removes the spool copy
of unchanged payloads by rereading the pinned source. A focused test verifies
that a 4 KiB unchanged payload and one short edit can share a 128-byte spool,
and that a source that changes between the visit and point read is refused.
The prototype took longer in this run. The ordinary path remains the default,
and `--max-spool-bytes` opts into the indexed path for disk-constrained updates.
This sample does not qualify release latency or the default path after its
verified-hash reuse change. [Raw observations](benchmarks/native-2027-indexed-replacement-2026-12-02.json)

### Release build measurements on fresh updates (2026-12-02)

The release comparison used the same 100,000-element fixture. Each timed
update started from an independent copy of a verified repository containing
only the predecessor on `main`. The order rotated over three rounds. Each
measurement includes durable acknowledgement. Fixture preparation, copying,
diff and export were outside the update timers. Filesystem caches
and host load were uncontrolled.

| Update path | Elapsed median (range) | Peak RSS median | Payload spool |
|---|---:|---:|---:|
| Previous release build | 4.30 s (4.12–5.04) | 249.4 MiB | 102.0 MiB calculated |
| Current release build, ordinary path | 4.19 s (3.62–4.53) | 249.3 MiB | 102.0 MiB calculated |
| Current release build, indexed path | 4.09 s (3.71–5.00) | 250.0 MiB | 2,140 bytes verified |

Every update created the same revision. An independent native reader checked
all 100,003 rows and the exact table inventory in one export per variant.
All archive input hashes matched. In a separate indexed run, a limit of
2,139 bytes failed and left the branch head at its predecessor. The same update
succeeded at 2,140 bytes, the sum of the two changed record envelopes. Spool
sizes exclude the temporary indexes and filesystem overhead.

The elapsed ranges overlapped and process RSS was similar on this host. The
indexed path primarily changes payload spool usage for sparse edits. This
fixture covers one native layout and one update size on Linux. Real
building models, larger archives and interactive host edit batches require
separate measurements. [Raw observations](benchmarks/native-2027-archive-release-2026-12-02.json)

### Native archive release scaling to one million elements (2026-12-02)

The fixture used 1,024 opaque bytes per element and three metadata rows.
At each size, both update paths started from separate copies of the same
initial repository and made one addition, one removal and one modification.
The indexed path used `--max-spool-bytes 8192`. Each cell reports one
release-build observation. Import and update include durable acknowledgement.
Filesystem caches and host load were uncontrolled.

| Elements | Initial import | Ordinary update | Indexed update | Compare | Ordinary export |
|---|---:|---:|---:|---:|---:|
| 500,000 | 33.92 s / 668 MiB | 31.66 s / 1086 MiB | 37.74 s / 1086 MiB | 11.21 s / 968 MiB | 37.13 s / 985 MiB |
| 1,000,000 | 101.88 s / 765 MiB | 87.25 s / 1262 MiB | 86.31 s / 1263 MiB | 25.96 s / 1067 MiB | 54.00 s / 1097 MiB |

Each cell gives elapsed time and peak process RSS. Both update paths produced
the same revision at each size. A separate native reader checked all 500,003
or 1,000,003 rows, including their keys, exact payloads and table inventory,
in both exports. All source archive hashes matched their starting values.

The 500,000-element workflow used the default archive and comparison limits.
At one million elements, the default initial import hit the 512 MiB native
record-byte limit and left `main` empty. The successful run used
`--max-records 1000010 --max-total-bytes 1100000000` for import and export.
Its comparison used `--max-record-checks 5000000 --max-input-bytes 3221225472`.
The byte limit concerns record keys and values. The physical container is
also checked against its separate file-size limit.

The comparison verifies both retained endpoints before the structural tree
diff. The tree diff read 166 nodes at 500,000 elements and 160 nodes at one
million. Endpoint verification still covers the full projections.

Both update paths still scan the complete input. Indexed updates reduce the
payload spool for sparse edits. Peak process RSS includes repository caches
and other allocations, so the spool budget cannot enforce a process memory
limit. These observations cover synthetic archival operations on one Linux
host. They do not measure host edit batches or rendering capacity.
[Raw observations](benchmarks/native-2027-archive-release-scale-2026-12-02.json)

### One-pass native archive export (2026-12-02)

Both release builds exported the same retained revisions to new files. The
one-pass prototype first checks the declared adapter through a bounded lookup.
It then verifies the complete immutable revision while populating a private
native database. Table inventory checks and file publication follow that scan.
The preceding exporter scanned the full revision once before starting to
reconstruct it and then scanned it again while writing. Timers include the
whole command and durable output publication. Host load and filesystem caches
were uncontrolled.

| Elements | Samples per path | Previous elapsed | One-pass elapsed | Previous peak RSS | One-pass peak RSS |
|---|---:|---:|---:|---:|---:|---:|
| 100,000 | 3 | 8.42 s | 5.53 s | 209 MiB | 211 MiB |
| 1,000,000 | 1 | 59.46 s | 117.12 s | 1095 MiB | 1098 MiB |

The repeated row reports medians. The first pair at one million elements did
not control cache state. Two follow-up pairs used the same preparation for
both commands. One read the repository file before each timed command. The
other requested targeted eviction of the file's cached pages before each
command. The eviction request was advisory. The order also reversed between
the two follow-up pairs.

| Repository cache preparation | Previous elapsed | One-pass elapsed |
|---|---:|---:|
| Read before each run | 45.16 s | 51.38 s |
| Eviction requested before each run | 188.54 s | 141.72 s |

A separate native reader checked keys, exact row bytes and table inventory
in all twelve exports. The retained repository witnesses and native input
hashes remained unchanged. The one-pass path was faster in the repeated
100,000-element test and did not show a consistent latency advantage at one
million. BIMopen Versions keeps the two-pass default and exposes the new path as
`--single-pass`. These measurements use one Linux host and cover archival
export. [Raw observations](benchmarks/native-2027-archive-one-pass-export-2026-12-02.json)

## Rust editor client incremental save scale (2026-12-02)

The release probe opens a real `bimv serve-stdio` child from the Rust editor
client. The fixture uses eight-byte opaque values and eight-byte keys. Each
initial model takes one complete baseline scan when the edit session opens.
Then one session submits 12 batches of each size, rotating the order and
scattering modifications over disjoint keys. Save times include local pipe
round trips, inspection of exact preimages, and a durable commit receipt.
Batch construction, opening and discarding the retained token are timed
separately or excluded from the acknowledgement measurement.

| Model records | Open edit session | Save 1 record | Save 100 records | Save 1,000 records | Recover first receipt |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.12 s | 14.40 ms | 141.41 ms | 1146.17 ms | 1.14 ms |
| 500,000 | 6.11 s | 17.94 ms | 187.70 ms | 1499.34 ms | 1.73 ms |
| 1,000,000 | 11.94 s | 14.93 ms | 180.72 ms | 1509.78 ms | 1.64 ms |
| 10,000,000 | 97.44 s | 11.18 ms | 149.63 ms | 1253.86 ms | 1.04 ms |

The three save columns report medians across 12 batches each. Session opening
and recovery each have one observation per model. The probe reconnects after
all 36 saves, recovers the first exact receipt and confirms that the working
branch still points to the latest revision. It then verifies every retained
record against the fixture and all 13,212 changed keys. Filesystem caches and
host load were uncontrolled. The raw report includes every timing, initial
import, process peak RSS and the explicit baseline limits. These are local
synthetic record measurements through the real client and child process.
BIMopen document capture, geometry, multiple editors and network replication
require separate qualification. [Raw observations](benchmarks/editor-client-incremental-save-scale-2026-12-02.json)

To repeat the probe, choose a private `TMPDIR` with enough local disk space
and use one of the model counts in the table:

```sh
cargo build --locked --release -p bimv-cli --bin bimv --example editor_save_scale
target/release/examples/editor_save_scale target/release/bimv 100000
```

### One protected read per editor batch (2026-12-02)

Batch preparation now reuses one pinned native read for all affected
preimages. The read opens after the batch preflight and first point-read
budget check. It checks the stored profile and exact revision, and the
repository's storage and format are checked again before returning. Existing
per-record checks and the guarded durable commit still apply.

The release A/B run reused the same editor client and benchmark driver with
both CLI builds. Each run started from a fresh synthetic model. It submitted
36 batches, recovered the first receipt after reconnecting, and verified every
final record. The initial, first-save and final revisions matched across
builds at both sizes. Host load and filesystem caches were uncontrolled.

| Model records | Batch records | Previous prepare | Pinned prepare | Previous total to durable receipt | Pinned total to durable receipt |
|---:|---:|---:|---:|---:|---:|
| 100,000 | 1 | 1.09 ms | 0.98 ms | 10.19 ms | 10.08 ms |
| 100,000 | 100 | 25.30 ms | 5.04 ms | 72.19 ms | 53.85 ms |
| 100,000 | 1,000 | 241.46 ms | 39.89 ms | 563.16 ms | 373.13 ms |
| 1,000,000 | 1 | 1.09 ms | 1.00 ms | 10.93 ms | 10.43 ms |
| 1,000,000 | 100 | 26.54 ms | 6.77 ms | 93.46 ms | 79.97 ms |
| 1,000,000 | 1,000 | 256.03 ms | 54.83 ms | 794.14 ms | 598.82 ms |

Each cell is the median of 24 samples per batch size and build for the
100,000-record fixture, or 12 for the 1,000,000-record fixture. The raw report
includes the spread within each trial and separates preparation from durable
commit. [Raw observations](benchmarks/editor-prepare-shared-read-2026-12-02.json)

### Grouped writes for value-only editor batches (2026-12-02)

For an ordinary draft that replaces several existing values, the writer
verifies every preimage, then stages the affected tree paths together. It
retains each final shared node once and preserves the original tree shape.
Canonical revision bytes and the guarded durable transaction stay the same.

The release A/B run reused the editor client and benchmark driver with both
CLI builds. Each run opened a fresh synthetic exact-record model, submitted
36 durable saves, recovered the first receipt after reconnecting, and verified
every record. Initial, first-save and final revisions matched across builds.
Filesystem caches and host load were uncontrolled.

| Model records | Batch records | Previous commit | Grouped commit | Previous total to durable receipt | Grouped total to durable receipt |
|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 1 | 10.71 ms | 10.97 ms | 12.76 ms | 12.74 ms |
| 100,000 | 100 | 68.45 ms | 55.10 ms | 77.83 ms | 64.91 ms |
| 100,000 | 1,000 | 446.23 ms | 278.22 ms | 502.72 ms | 351.46 ms |
| 1,000,000 | 1 | 12.14 ms | 12.27 ms | 14.14 ms | 14.35 ms |
| 1,000,000 | 100 | 136.53 ms | 102.95 ms | 149.94 ms | 115.93 ms |
| 1,000,000 | 1,000 | 1038.05 ms | 601.73 ms | 1149.56 ms | 714.85 ms |

Each cell is the median of 24 samples per batch size and build for the
100,000-record fixture, or 12 for the 1,000,000-record fixture. The raw report
includes the spread within each trial and separates preparation from durable
commit. [Raw observations](benchmarks/editor-grouped-writer-2026-12-02.json)

## Native 2027 document-slot round trips

A single Linux development-build run imported each original model into a
fresh repository and exported the retained revision to a new file.
An independent read-only database comparison checked the entire table
inventory, row counts, keys and exact value bytes. The source files'
checksums matched before and after the operations.

| BIMopen sample | Tables | Rows | Import (s) | Export (s) | Import peak RSS (MiB) | Export peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `casa.bpr` | 13 | 823 | 0.42 | 0.19 | 33.2 | 29.3 |
| `roofs.bpr` | 18 | 814 | 0.28 | 0.18 | 33.4 | 30.0 |
| `garden.bpr` | 15 | 1,417 | 19.71 | 8.77 | 147.6 | 132.7 |
| `villa-aurora.bpr` | 21 | 1,904 | 2.94 | 1.36 | 53.0 | 42.9 |

The records matched in every sample, including empty slot tables and the
584-byte slot value in the villa sample. Peak RSS is for the individual
CLI process as measured by GNU time. These single observations describe
archive behavior and development-build resource use on one machine.
The garden's roughly 64 MiB container also illustrates why row count
alone is insufficient to characterize the workload.

A later Linux regression check repeated the archive round trip with the
distributed Garden and Villa Aurora samples. Independent read-only
comparison matched every table, key and record value byte for both
samples (15 tables and 1,417 records for Garden, 21 tables and 1,904
records for Villa Aurora). The original file checksums matched after the
run. This check covered the archive and reconstruction path without
measuring rendering or visual comparison.

### Distribution samples in release mode

Three sequential release-build runs used a fresh repository and destination
for each sample. The local filesystem cache was left in its normal state.
Each round trip repeated the independent table and record comparison
described above. Times and peak RSS are medians, with observed ranges
in parentheses.

| Sample | Import (s) | Export (s) | Import peak RSS (MiB) | Export peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: |
| `garden.bpr` | 1.49 (1.49–1.59) | 0.62 (0.61–0.64) | 133.9 (133.9–134.0) | 118.7 (118.4–118.9) |
| `villa-aurora.bpr` | 0.24 (0.23–0.24) | 0.09 (0.09–0.11) | 39.4 (39.3–39.5) | 28.8 (28.6–29.0) |

All six exports preserved the full table inventory, keys and values.
Garden had 15 tables and 1,417 records, while Villa had 21 tables and
1,904 records. These measurements cover local import and export of two
distribution samples. Million-object throughput, repeated revision saves,
and remote transfer latency require separate measurements.

### Exact import retry and unchanged update

Two independent release builds compared `5c0225a` with `feff075` on
Linux x86-64, ext4 and rustc 1.99.0. The CLI ran sequentially, with one
warm-up and five measurements per sample, build and operation. Build order
alternated between trials and the filesystem caches were left in their
normal state. Each build seeded its own local repository. An exact retry
reused the first import transaction and returned its original receipt and
revision. The unchanged update used that revision as the expected head,
with a new transaction and a zero-byte payload spool, and returned the
same revision without a new receipt.

| Sample | Operation | Before (s), median (range) | After (s), median (range) |
| --- | --- | ---: | ---: |
| `garden.bpr` | Exact import retry | 1.502 (1.334–1.800) | 1.187 (1.114–1.454) |
| `garden.bpr` | Unchanged update | 0.915 (0.885–1.143) | 0.749 (0.663–0.839) |
| `villa-aurora.bpr` | Exact import retry | 0.261 (0.225–0.313) | 0.234 (0.179–0.269) |
| `villa-aurora.bpr` | Unchanged update | 0.167 (0.150–0.198) | 0.153 (0.106–0.160) |

Times include process startup, source access and verification. The observed
Garden medians fell by 21% and 18%, respectively. The Villa ranges overlap
for both operations. These measurements cover an exact retry and an
unchanged update on two local source files. Updates with changed payloads
and large-project throughput require separate measurements.

### Sparse update of 500,000 native 2027 elements

Independent Linux x86-64 release builds compared `5c0225a` with
`ef2602a` using Rust 1.99.0 and local ext4 storage. The synthetic model
had 500,000 element rows at 256 bytes each, three metadata rows and
empty types and views tables. The update added, removed and modified
one element each. Each timed command started from a fresh copy of the
same seeded repository. Three sequential rounds rotated the order of
the four variants. Copying, fixture preparation and export verification
were outside the timer; durable acknowledgement was included.
Filesystem caches and host load were uncontrolled.

| Update path | Before (s), median (range) | After (s), median (range) |
| --- | ---: | ---: |
| Ordinary spool | 12.120 (11.542–12.497) | 9.430 (8.570–13.733) |
| Indexed, 8 KiB spool cap | 12.279 (12.260–23.794) | 9.062 (8.898–12.164) |

All twelve updates produced the same revision. An independent redb reader
compared the exact table inventory and all 500,003 keys and values in
one export for each variant. The observed median fell by 22% for the
ordinary path and 26% for the indexed path. The ordinary ranges overlap
and the indexed baseline contains a slow observation. These measurements
cover a sparse edit on synthetic records; they do not establish a
release threshold or predict the speed of live editor updates.

## Browser picking ID preparation

A synthetic Chrome check used 100,000 mesh parts with 100 vertices
each. The old and batched encoders produced identical 40,000,000 bytes
for the WebGL color attribute. With a no-op upload sink, the median
CPU preparation time was 71.70 ms before and 13.00 ms after, from seven
measured runs per implementation after two warm-ups. The test
alternated implementation order. These timings exclude GPU uploads,
draw calls, readback and input latency.

A separate WebGL 2 check in the same Chrome process used SwiftShader
to confirm nearest-surface selection, selection of two mesh parts as
the same element, selection of the background and section clipping.

## Comparison draw ranges

A synthetic Chrome WebGL 2 check with SwiftShader rendered 199
unchanged triangles, one changed triangle and its previous geometry.
The rendered pixels and selected element matched the original implementation.
Submitted indices dropped from 1,809 to 1,206 per comparison redraw,
including the previous-geometry passes, and from 1,200 to 600 per pick.
These are submission counts, independent of GPU or end-to-end frame time.

The viewer merges adjacent index ranges within each surface layer and
falls back to shader filtering if more than 128 ranges would be needed.
The check covered fallback admission with 129 alternating ranges.

A separate Chrome WebGL 2 check with SwiftShader exercised the section
fill with 200 unchanged closed boxes and one changed box. For one
active cutting face, the stencil pass submitted 7,236 indices before
range reuse and 36 afterward. The old path, range path and forced
fallback rendered identical pixels, including 4,356 pixels with the
cap fill colors. These are counts from a synthetic scene; frame
latency and real-model section performance were not measured.

A selection-outline check rendered 200 unchanged closed boxes and four
changed boxes in Chrome WebGL 2 with SwiftShader. For one selected
changed box, occluder submission fell from 7,308 to 108 indices with
identical pixels, including 396 outline pixels. Forced shader fallback
and a multiple-part selection also matched their previous pixels.
These are submission counts, not frame timings.

The archived Casa sofa comparison was also rendered in Chrome WebGL2
with SwiftShader. With the sofa selected and one section face active,
the viewer submitted 155,760 indices before the two changes and
78,312 afterward. Framebuffer pixels and picking at 25 points around
the sofa matched, including a successful sofa pick. Seven batches of
five synchronous draws per variant, alternating order after one warm-up,
had a 0.12 ms median per draw including `gl.finish` in both builds.
The observed ranges were 0.08–0.30 ms and 0.08–0.40 ms. This small
isolated software-renderer run does not establish a frame latency
improvement or a capacity limit on hardware GPUs.

## Editor selection and save at ten million records

The extended `editor_save_scale` example ran against the real supervised
CLI on Linux x86-64, ext4 and Rust 1.99.0 release builds, using engine
commit `ad7a2fa`. Each run started from eight-byte opaque values, saved
36 batches, reconnected, recovered the exact first receipt and verified
every final projected record. The test changed exactly 13,212 distinct
records at each model size.

| Model records | Initial import | Open edit session | Exact final verification | Save 1 record | Save 100 records | Save 1,000 records |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 100,000 | 2.67 s | 0.63 s | 0.65 s | 11.49 ms | 50.04 ms | 257.05 ms |
| 10,000,000 | 408.21 s | 109.62 s | 93.97 s | 9.57 ms | 82.09 ms | 604.51 ms |

After reconnecting, each selection included one known changed element
and otherwise selected unchanged elements. The test verified the exact
before and after commitments and then checked every returned payload.

| Model records | Selection | Compare | Read values |
| ---: | ---: | ---: | ---: |
| 100,000 | 32 | 2.58 ms | 1.67 ms |
| 100,000 | 256 | 18.49 ms | 9.12 ms |
| 10,000,000 | 32 | 4.26 ms | 1.91 ms |
| 10,000,000 | 256 | 32.15 ms | 14.53 ms |

Save, comparison and read times are medians of 12 observations each and
include the local editor pipe round trip. Import, session opening and
final verification are single observations. The selected comparison
reports commitments; its timer excludes the separate payload request.
These synthetic timings do not qualify real ten-million-object geometry,
network collaboration or the BIMopen plugin.

### End-to-end rerun at ten million records

The same `editor_save_scale` harness ran on Linux x86-64 at signed source
`fc6f218` with release builds. It repeated 36 saves, recovered the exact
first receipt after reconnecting and checked every final projected record.
The 13,212 distinct modified records and all other record values matched
the independent expected values.

| Operation | Earlier run, engine `ad7a2fa` | Rerun, engine `fc6f218` |
| --- | ---: | ---: |
| Initial import | 408.21 s | 378.59 s |
| Open edit session | 109.62 s | 112.07 s |
| Exact final verification | 93.97 s | 112.03 s |
| Save 1 record | 9.57 ms | 14.51 ms |
| Save 100 records | 82.09 ms | 167.70 ms |
| Save 1,000 records | 604.51 ms | 1,183.12 ms |
| Compare 32 selected addresses | 4.26 ms | 8.33 ms |
| Read 32 selected values | 1.91 ms | 3.69 ms |
| Compare 256 selected addresses | 32.15 ms | 60.90 ms |
| Read 256 selected values | 14.53 ms | 27.30 ms |

The one-off import, open and verification times are single observations.
Save and selection figures are medians of 12 observations per size and
include the local editor round trip. The two runs were performed
separately. Their timing differences do not isolate an implementation
change. The rerun qualifies functional behavior for the synthetic model
size and leaves the isolated 100,000-record opening improvement
unconfirmed at ten million records.

Rerun CLI SHA-256 `e533f532a2c998a8b4de19671270986cf99a18ed9731aeb621d54b3ef5dd9189`.
Harness SHA-256 `5f8caf20b46b9ac25bd089920ccb7ee852407dc0c5ba17ebfe3c2e180bae9b85`.

### Paired editor comparison at 100,000 and one million records

Separate Linux x86-64 release builds of `ad7a2fa` and `fc6f218` ran under
the same `fc6f218` harness. At each size, three pairs alternated the order
of the older and current CLI. Each run seeded a fresh repository through
the same harness, performed 36 saves, recovered an earlier receipt and
verified all final projected records. Both builds produced the same
initial, recovered and final revision identities, and changed 13,212
distinct records per run.

| Size | Operation | Older median (range) | Current median (range) |
| ---: | --- | ---: | ---: |
| 100,000 | Open (s) | 0.989 (0.924–1.011) | 0.595 (0.575–0.701) |
| 100,000 | Save 1 (ms) | 11.39 (11.16–11.42) | 10.96 (10.88–10.96) |
| 100,000 | Save 100 (ms) | 55.33 (54.14–55.79) | 52.24 (51.16–54.88) |
| 100,000 | Save 1,000 (ms) | 305.75 (253.46–309.24) | 293.71 (255.27–294.74) |
| 100,000 | Compare 256 (ms) | 23.48 (22.51–24.90) | 22.28 (18.99–25.82) |
| 100,000 | Read 256 (ms) | 13.30 (12.34–13.92) | 11.24 (10.84–14.57) |
| 1,000,000 | Open (s) | 7.010 (6.885–9.898) | 6.909 (5.656–8.041) |
| 1,000,000 | Save 1 (ms) | 10.86 (9.84–14.82) | 11.69 (10.26–11.83) |
| 1,000,000 | Save 100 (ms) | 84.55 (65.89–100.21) | 84.57 (77.26–86.51) |
| 1,000,000 | Save 1,000 (ms) | 475.55 (411.21–554.50) | 501.27 (394.19–515.81) |
| 1,000,000 | Compare 256 (ms) | 30.14 (26.61–37.25) | 39.94 (26.17–42.05) |
| 1,000,000 | Read 256 (ms) | 13.84 (12.86–18.69) | 19.21 (12.71–20.72) |

The range for each save or selection is the spread of the three run
medians, each based on 12 requests. Opening is one observation per run.
Opening improved in all three pairs at 100,000 records. At one million
records the reported ranges overlap, including the higher current medians
for selected comparisons and reads. These pairs do not reproduce the
near doubling in save times observed in the separate ten-million-record
runs. They do not establish its cause or characterize ten-million-record
scalability under paired conditions.

Older CLI SHA-256 `6399cf9911aa1ef1cb9b30b3acbf64ea609d98df91ddce1124627ccb73a3003f`.
Current CLI and harness hashes match the preceding rerun.

### Editor responsiveness during a background opening

The `editor_save_scale` release harness ran synchronously and with
`--background-open` on Linux x86-64 at engine commit `0d97d46`.
Both runs seeded a separate repository from the same one-million-record
fixture, made 36 saves, recovered the first receipt and verified every
final record. The initial, historical and final revisions were identical.

The background run cancelled and collected an initial opening after
waiting 50 ms, then started a fresh opening. During verification the
editor client alternated a branch-head request and a job poll every
10 ms. The command-line tool was otherwise idle.

| Observation | Result |
| --- | ---: |
| Synchronous opening, one run | 4.940 s |
| Background opening collected, one run | 5.096 s |
| Start request | 0.252 ms |
| Cancellation request through terminal cancellation observed | 0.316 ms |
| Branch head while opening, 485 requests | 0.283 ms median, 0.375 ms p95, 0.466 ms maximum |
| Poll returning running, 485 requests | 0.141 ms median, 0.183 ms p95, 0.218 ms maximum |

These observations measure the supervised local pipe. The verification
still scans the complete model. The observed cancellation concerns this
one request on a local disk; blocked filesystem I/O and simultaneous
large jobs were not measured.

CLI SHA-256 `4dad7e68dc87485c465696fd47bffc9b09830ee38acdf05b4a08194fef370458`.
Harness SHA-256 `3284b19a031a217ab2a6e9d7e0c0981c4cf2d36327935b3a1fc270c7781cb6ba`.

## Native revision scan without per-node copies

Independent Linux x86-64 release builds at `3d472b3` and `8320097`
read the same one-million-row synthetic revision on local ext4, using
Rust 1.99.0. Keys and raw values were eight bytes each. A new process
opened the repository for each trial, then timed only the requested
operation. Five measured pairs alternated build order after one warm-up
pair. Filesystem caches were left in their normal state.

| Operation | Before (s), median (range) | After (s), median (range) | Logical work, both builds |
| --- | ---: | ---: | ---: |
| Open and verify retained snapshot | 11.55 (10.51–12.67) | 11.08 (9.74–12.00) | 247,004,977 |
| Verify and stream all records | 9.03 (8.19–9.57) | 8.05 (7.51–9.31) | 247,040,372 |

Every opening matched the expected declaration, row count and logical
byte count. Every stream checked the expected addresses and values
for the million synthetic records. The medians fell by 4% and 11%,
respectively, with overlapping observed ranges. The timers exclude
repository opening, editor transport and host integration. This run
does not establish the gain at ten million records.

## Native snapshot opening with a fixed declaration address

Two Linux x86-64 release builds (Rust 1.99.0, Intel Core i9-9880H) opened
the same retained model of 100,000 synthetic records. Keys and raw values
were eight bytes each. The baseline was `5645edf`. Both versions use the
same canonical declaration address. The candidate uses its fixed value
during record verification. Seven measured pairs alternated build order
after one warm-up pair. Timing starts after each process opens the native
repository.

| Implementation | Median (ms) | Range (ms) |
| --- | ---: | ---: |
| Baseline | 988.21 | 957.59–1,148.15 |
| Reuse canonical declaration address | 803.08 | 739.97–852.60 |

Every run found the same declaration identity, 100,000 records,
2,300,000 logical record bytes and 24,404,861 work units. The median fell
by about 19% on this fixture. The measurement excludes initial import,
repository opening, editor transport and format-host work. The gain
at ten million records and on real models remains unmeasured.

## Bounded record decoding

A portable-core release probe on Linux x86-64 (Rust 1.99.0, Intel Core
i9-9880H) decoded a prebuilt sequence of 100,000 record envelopes ten
times per run. It alternated the decoder at `e60286a` with the decoder
that shares the time check for adjacent byte charges and reuses the
framing reader's field-limit checks. Nine pairs ran in one process
after warm-up, with a real monotonic clock.

| Decoder | Median (ms) | Range (ms) |
| --- | ---: | ---: |
| Baseline | 772.40 | 764.77–882.70 |
| Combined adjacent checks | 724.18 | 712.95–757.67 |

Both decoders produced the same projected identities, payload checks and
counters for one million records, 53 million input bytes and 68 million
work units. The median fell by 6.2% on this decoder-only workload.
Storage access, editor round trips and complete revision opening are
outside this measurement.

## Treap rank reuse during paired snapshot opening

A Linux x86-64 release probe (Rust 1.99.0, Intel Core i9-9880H) opened
two retained model revisions with 100,000 synthetic records each and
sparse, divergent edits. The probe ran the paired scanner at `556ce8f`
and a scanner that carries the computed parent rank down the active path.
It alternated order over eleven measured pairs after warm-up inside one
process. Both scans read the same repository.

| Paired scanner | Median (ms) | Range (ms) |
| --- | ---: | ---: |
| Baseline | 381.42 | 374.80–386.79 |
| Reuse parent ranks | 364.14 | 351.39–366.88 |

Revision and declaration IDs, record summaries and all operation
counters matched, including 15,400,314 input bytes, 29,759,051 work units,
and 4,718,765 peak staging bytes. The paired opening median fell by
4.5%. An earlier variant that kept ranks in cached subtrees was
discarded after it increased the peak staging allowance without a
clear timing benefit. These observations cover paired opening with
shared native subtrees, without merge planning, writing or editor transport.

## Pinned revision value pages

Independent Linux x86-64 release builds at `f2ebe05` and `eadaaf3`
read the same one-million-row synthetic revision on local ext4, using
Rust 1.99.0. The keys and raw values were eight bytes each. The same
4,096 sampled keys were read in a scattered order or sorted by their
projected tree IDs before paging. Each process checked the exact
projected bytes and BLOB commitments before timing its pages. Seven
measured process pairs alternated build order after a warm-up pair.
Each run averaged 64 pages for sizes 1 and 32, or 16 pages for size 256.
Medians and ranges below are across those per-process averages.

| Requested order | Records per page | Before (ms), median (range) | After (ms), median (range) |
| --- | ---: | ---: | ---: |
| Scattered | 1 | 0.207 (0.196–0.231) | 0.209 (0.195–0.227) |
| Scattered | 32 | 2.830 (2.675–3.720) | 2.668 (2.035–3.830) |
| Scattered | 256 | 19.175 (13.526–23.620) | 12.855 (9.987–19.529) |
| Sorted by tree ID | 1 | 0.210 (0.175–0.343) | 0.206 (0.183–0.226) |
| Sorted by tree ID | 32 | 2.552 (2.378–2.771) | 1.558 (1.505–1.839) |
| Sorted by tree ID | 256 | 19.739 (15.110–23.548) | 11.421 (10.818–11.923) |

The two sorted multi-record cases had nonoverlapping observed ranges.
The scattered 256-record median fell by 33%, with overlapping ranges.
Single-record reads do not allocate the node cache. These timings
include native page verification and allocation. They exclude editor
pipe I/O, host projection and browser rendering.

### Selected comparison across two revision roots

A separate Linux x86-64 release run compared `2919689` with
`085d3b5` on local ext4 with Rust 1.99.0. Two revisions shared the
same one-million-element seed and differed at one record. Each page
queried that changed key and either 31 or 255 unchanged keys. The
scattered and sorted variants used the same keys within each page,
with the sorted variant ordering those keys by projected tree ID.
Every page was checked before timing for the changed key and its
exact before and after BLOB commitments. Seven process pairs were
measured with alternating build order after a warm-up pair. Each
process averaged 64 pages for size 32 or 16 pages for size 256.

| Requested order | Records per page | Separate caches (ms), median (range) | Shared cache (ms), median (range) |
| --- | ---: | ---: | ---: |
| Scattered | 32 | 2.127 (1.965–2.546) | 1.566 (1.433–1.650) |
| Scattered | 256 | 17.171 (16.243–21.728) | 12.404 (10.837–16.022) |
| Sorted by tree ID | 32 | 3.565 (2.018–3.811) | 2.543 (1.718–2.988) |
| Sorted by tree ID | 256 | 12.737 (12.616–16.429) | 9.429 (8.739–12.361) |

The per-case medians fell by 26–29%. The sorted 32-record ranges
overlap. These measurements cover selected commitment comparison
through the native library on Linux. They exclude loading changed
payloads, client transport and rendering.

## Retained editor cache observation paging

A release build at source commit `71babc3` compared fetching eight
two-row pages from the same private cache on Linux x86-64 on a
Core i9-9880H. The synthetic cache retained 16 model delta manifests,
their complete assemblies and a shared set of three chunks. Each
complete verification read 285,214,746 payload bytes, excluding
manifest reads. The ordinary listing verified that data eight times.
The retained observation verified it once and paged metadata in memory.

| Method | Minimum (s) | Median (s) | Maximum (s) |
| --- | ---: | ---: | ---: |
| Verify the cache for every page | 9.643 | 12.336 | 26.782 |
| Verify once, then page the observation | 1.207 | 2.225 | 3.182 |

Seven measurements per method alternated execution order after one
warm-up per method. Serialized results matched for all eight pages in
every run. Timings include verification and page creation, with an
ordinary warmed filesystem cache and uncontrolled background load.
They exclude fixture creation, editor IPC, native delta import and
network transfer. The payloads are synthetic transport fixtures.

## Direct reads of changed native record payloads

A Linux x86-64 release harness ran the original comparison from
`49d2683` and direct BLOB reads from `7b9ea5e` in the same process,
on 100,000 synthetic 32-byte records with one modification in ten.
Both received the same checked native snapshot pair. Each returned
10,000 rows with identical addresses and before/after commitments.
Five measured runs per implementation alternated order after warm-up.

| Changed-record traversal | Minimum (ms) | Median (ms) | Maximum (ms) |
| --- | ---: | ---: | ---: |
| Revision point lookup for each side | 4,730.50 | 4,840.01 | 5,775.99 |
| Direct lookup by verified BLOB commitment | 239.83 | 244.30 | 255.88 |

The benchmark raised the fixture's initial change allowance to 100,001
and the operation work allowance to compare both implementations on
the same input. Accounted work was 1,010,398,175 versus 310,818,175
units. The timing includes the changed-tree walk, record resolution and
result collection, and excludes opening the snapshots, import, export,
BIM geometry and editor transport. This is a synthetic local workload.

## Paged merge bases across a 48,383-revision graph (2026-12-24)

A portable release-mode probe at `bea11f5` constructed 128 independent
children of one root. Two branches each merged those children in a
separate chain and then added 24,000 linear revisions per branch. The
128 original children are exactly the maximal common ancestors. Both
paths returned the complete expected list in ID order across eight pages
of 16 rows.

| Eight-page listing | Revision reads | Min / median / max (ms) |
| --- | ---: | ---: |
| Verify the graph for every page | 387,064 | 1,427.488 / 1,458.017 / 1,515.477 |
| Verify once and page the retained result | 48,383 | 176.237 / 184.696 / 204.936 |

Retaining the result eliminated seven graph walks and reduced the median
listing time by 87.3% in this workload. The retained listing includes
the complete first verification. A separate batch of 10,000 calls after
verification had a median per-page cost of 68.981 ns across seven runs
and performed no additional revision reads.

One warm-up pair preceded seven measured pairs, alternating the order of
the two paths. The probe used default graph bounds and encoded revisions in
an in-memory ordered map. Timings cover graph loading and verification and
page construction. They exclude fixture generation, persistent storage,
transport, JSON serialization and browser rendering. The machine was a
Linux x86_64 host with an Intel Core i9-9880H and Rust 1.99.0. These timings
do not establish the end-to-end delay for the first page in the editor.

Raw samples, in pair order:

| Measurement | Samples |
| --- | --- |
| Fresh per page, ms | 1,515.477, 1,470.938, 1,457.506, 1,427.488, 1,469.939, 1,443.232, 1,458.017 |
| Retained result, ms | 184.696, 188.798, 176.509, 180.632, 189.114, 204.936, 176.237 |
| Additional retained page, ns | 70.934, 68.260, 77.510, 68.981, 78.060, 67.934, 67.754 |

### First query on the same revision graph (2026-12-24)

A separate portable release-mode run compared the implementation in
`1bb8920` with the combined reachability and dominance walk. Both versions
ran in the same process, on the same 48,383 encoded revisions and with the
same default limits. Every run read the full graph once and returned
the same 128 expected bases. After two warm-up pairs, ten measured pairs
alternated implementation order. The machine was available to other
processes during the run.

| First query | Min / median / max (ms) | Accounted work units |
| --- | ---: | ---: |
| Separate topological sort and completed reachability walk | 179.578 / 197.736 / 234.582 | 436,589 |
| Reuse load order and propagate both flags together | 137.036 / 152.159 / 192.362 | 194,040 |

The median fell by 23.0%. The ranges overlap. The accounted peak scratch
remained 17,043,008 bytes because graph loading dominated that peak.
These timings cover the portable in-memory graph query, excluding
database access, pagination, transport and rendering.

| Implementation | Raw samples in milliseconds, in pair order |
| --- | --- |
| Baseline | 194.635, 194.479, 179.578, 212.551, 192.829, 200.206, 209.813, 195.266, 207.466, 234.582 |
| Updated | 144.197, 144.206, 151.899, 192.362, 137.036, 144.273, 153.238, 152.419, 159.934, 159.652 |

### Divergence counts on the same revision graph (2026-12-25)

The portable release-mode probe repeated the comparison for revision
distance on the 48,383-revision fixture. Both implementations read the
full graph once and returned 24,127 revisions exclusive to each branch
and 129 common revisions. The baseline was `728fef9`. Ten measured pairs
alternated implementation order after two warm-up pairs.

| Revision distance | Min / median / max (ms) | Accounted work units |
| --- | ---: | ---: |
| Separate topological sort | 378.699 / 399.759 / 498.453 | 436,461 |
| Reuse graph load order | 292.742 / 303.032 / 438.681 | 242,423 |

The median fell by 24.2%. The ranges overlap and other processes could
use the host during the run. The bounds still cover the complete graph,
including histories that have no common ancestor. The timing excludes
database access, transport and rendering.

| Implementation | Raw samples in milliseconds, in pair order |
| --- | --- |
| Baseline | 397.787, 383.248, 418.022, 402.011, 498.453, 401.732, 406.341, 378.699, 385.331, 393.140 |
| Updated | 297.035, 299.331, 317.215, 301.826, 366.495, 343.326, 438.681, 301.765, 292.742, 304.239 |

## Background recovery responsiveness on one million records

The release `editor_save_scale` harness used `--background-recover` with
engine commit `ffc3c5a` on Linux x86-64, Rust 1.99.0, an Intel Core
i9-9880H and local ext4. The synthetic fixture contained one million
records with eight-byte payloads. The client made 36 saves, touching
13,212 distinct records, then reconnected under the same branch and
recovered the first saved receipt in 0.844 ms.

A new transaction identifier on the same first batch forced a verified
miss against the unchanged historical base. Three pairs alternated the
order of synchronous and background recovery in the same child process.
Each pair first started a separate background recovery, waited 50 ms,
then requested and collected cancellation. While the measured background
recoveries ran, the client alternated a branch-head request and a job
poll, with a 10 ms pause after each running response.

| Observation | Result |
| --- | ---: |
| Synchronous verified miss, seconds in pair order | 5.616, 8.844, 8.763 |
| Background verified miss, seconds in pair order | 6.114, 6.573, 9.071 |
| Background start, milliseconds | 0.181, 0.179, 0.223 |
| Cancellation through observed terminal state, milliseconds | 0.367, 0.321, 5.943 |
| Branch head while running, 1,996 requests | 0.356 ms median, 1.450 ms p95, 22.359 ms maximum |
| Poll returning running, 1,996 requests | 0.152 ms median, 0.330 ms p95, 7.320 ms maximum |

Each background miss reported exactly 1,000,000 verified records. All
observed branch heads matched the last saved revision, and the final
verification matched every expected record. Timings overlap and the
sample does not establish a scan speedup. It measures continued local
editor responsiveness during the scan. Filesystem caches were left in
their normal state. Network collaboration, blocked disk I/O, and host UI
rendering were outside the run.

CLI SHA-256 `43af2677957df2e334ade43f2c62917a32ae9a36915fd8129acd30d30beb3631`.
Harness SHA-256 `d0658f4efe2fe26868866f0ddf5b90eecea492b782058668d0db0d08e44d93aa`.

## Exact projection export at one million records

The release `editor_save_scale` harness used `--projection-export` with
engine commit `7855df6` on Linux x86-64, Rust 1.99.0, an Intel Core
i9-9880H and local ext4. The synthetic fixture contained one million
records with eight-byte payloads. The client made 36 saves, touching
13,212 distinct records, then reconnected and exported its exact final
revision. It deleted the first export in the temporary outbox before
timing a fresh background export of the same revision.

| Observation | Result |
| --- | ---: |
| Synchronous export | 6.185 s |
| Background export through receipt collection | 9.368 s |
| Cancellation through observed terminal state | 0.411 ms |
| Branch head while running, 854 requests | 0.373 ms median, 1.821 ms p95, 7.671 ms maximum |
| Poll returning running, 854 requests | 0.157 ms median, 0.719 ms p95, 6.026 ms maximum |
| Projection size | 58,000,181 bytes |
| Portable read, checksum and per-record verification | 2.361 s |

The cancellation probe waited 50 ms before cancelling and left no output.
The background run alternated a branch-head request and a job poll with
a 10 ms pause after each running response. Both completed exports returned
the same checksum. The portable reader verified the final projection using
that receipt and checked every expected key and payload, including
uniqueness. An independent native scan also matched all one million records.

One run per mode cannot isolate the cost of background execution from
system load, cache state or polling overhead. The measured outcome is that
the editor continued to answer while exporting a complete projection.
This does not measure document reconstruction, host rendering, network
transfer or blocked filesystem I/O.

CLI SHA-256 `d033a0ad585ed90c9b175ac4cd196906d8962bae76de0664f0b7070c30a8f814`.
Harness SHA-256 `54acf838c94490aecfa5437cc02012bdb49b7d0ac33cf6e3aafd5b13b8a2bd74`.

## Editor projection export of distributed BIMopen 2027 samples

A Linux x86-64 debug build based on `5479e42` with the exact-record
archive projection change imported the distributed samples into separate
temporary repositories. For each repository the Rust client exported the
exact archived revision through the background editor protocol and
verified the resulting file through the portable projection reader.
A separate read-only archive scan matched every record address, payload
length and SHA-256 digest. The source files retained their original
checksums. Both declarations retained representation-only identity with
incremental editing disabled.

| Sample | Projection records | Projection bytes | Largest record payload | Export | Reader verification |
| --- | ---: | ---: | ---: | ---: | ---: |
| Garden | 1,418 | 47,282,302 | 25,880,624 bytes | 5.99 s | 6.53 s |
| Villa Aurora | 1,905 | 6,032,740 | 1,705,634 bytes | 0.88 s | 0.82 s |

The counts include the archive inventory record and exclude the adapter
declaration. Reader verification includes building the test's address and
digest map, separate from the independent source scan. These are debug
qualification timings from one run per sample. They establish the exact
record handoff for these archives, with no host document application or
semantic merge in the measured path.

### Detached native materialization of the 2027 samples

A Linux x86-64 debug build based on `28b5a0b` with the detached
materialization change reconstructed a new native file for each sample from
its editor projection and receipt. The source repository was moved out of
its original path before materialization. After restoring the repository
path, importing the reconstructed file against the original archived
revision reported no changed native records for either sample. The original
sample file checksums remained identical.

| Sample | Native records | Projection bytes | Reconstructed file bytes | Materialization |
| --- | ---: | ---: | ---: | ---: |
| Garden | 1,417 | 47,282,302 | 79,712,256 | 5.26 s |
| Villa Aurora | 1,904 | 6,032,740 | 12,603,392 | 0.62 s |

Native record counts exclude the table inventory record. This check compares
the retained archive content and inventory. The rebuilt container layout and
file size depend on database storage, and the measurements cover one debug
run per sample.

## Editor responsiveness during preparation of a 48 MiB delta

At `a694b62`, a Linux x86-64 release build received a complete
50,375,833-byte portable delta for a synthetic opaque file. The source
changed a small baseline to 48 MiB of seeded bytes. Each trial used a
fresh receiver with the same baseline, a private copy of the complete
cache, and no existing assembled artifact. The sender and the original
transport files were unavailable during intake. The order was sync,
background, background, sync, with two trials per path.

| Trial | Synchronous import (s) | Background preparation (s) | Explicit import (s) | Head queries during preparation | Head p95 (ms) | Head max (ms) |
|---|---:|---:|---:|---:|---:|---:|
| Sync 1 | 5.224 | | | | | |
| Background 1 | | 2.829 | 2.945 | 413 | 2.922 | 5.459 |
| Background 2 | | 2.292 | 3.224 | 358 | 3.899 | 7.243 |
| Sync 2 | 5.202 | | | | | |

An immediate cancellation returned a terminal state in 0.386 ms.
This cancellation sample does not establish a bound for an active
filesystem call. During both background preparations the working head
was readable and no received reference existed before explicit import.
Neither path moved the working head. An export from one run of each path
matched the synthetic file checksum.

The background path kept the editor responsive during preparation and
left approximately 3 seconds of blocking native intake. Its combined
time was 5.52–5.77 seconds in this run. The synchronous path took
5.20–5.22 seconds. The measurement does not qualify network latency,
structured model semantics, or native intake responsiveness on larger
histories. The head sample includes local pipe and JSON handling.

### Background native intake of the same 48 MiB delta

At `555a407`, a Linux x86-64 release run used the same deterministic
50,375,833-byte artifact and fresh-replica procedure. This time both
preparation and explicit native intake ran in the worker. From the
editor's point of view each phase starts with a request and ends with
polling its terminal result. Between polls the host requested the current
working head through the same pipe. Trials were interleaved sync,
background, background, sync, background, sync.

| Trial | Sync total (s) | Background prepare (s) | Background intake (s) | Intake head samples | Intake head p95 (ms) | Intake head max (ms) |
|---|---:|---:|---:|---:|---:|---:|
| Sync 1 | 2.851 | | | | | |
| Background 1 | | 1.205 | 1.297 | 175 | 0.357 | 316.16 |
| Background 2 | | 1.148 | 1.287 | 174 | 0.373 | 315.68 |
| Sync 2 | 2.560 | | | | | |
| Background 3 | | 1.376 | 1.666 | 227 | 0.395 | 413.98 |
| Sync 3 | 2.458 | | | | | |

During preparation the working-head p95 was 0.335–0.367 ms across
219, 211 and 252 samples. The maximum in that phase was 0.519 ms.
The native intake path allows reads during the job, with a much longer
observed tail than preparation. The experiment did not isolate the phase
responsible for those stalls. Background totals (2.43–3.04 s) overlap
the same-run synchronous totals (2.46–2.85 s). System load and cache
state were not isolated from other processes.

An additional trial closed the editor after starting the native
transaction without collecting its receipt. Reopening and retrying the
original cache artifact returned the same revision without inserting
objects or creating the reference again. Three exports, from one
synchronous trial, one background trial and the recovered trial, matched
the original synthetic file checksum. The working branch head stayed at
the baseline throughout.

### Status polling without a live head read

At `cdef2ff`, the same release benchmark used the identical
50,375,833-byte artifact and fresh-replica procedure. On one Linux
x86-64 build the two host modes alternated: status polling with the
working head observed at job acceptance, and the same status polling
with an additional ordinary head read each cycle. Loops slept 5 ms
between polls. System load (one-minute average 15.07–16.04) was observed,
not isolated. Status samples below exclude the terminal receipt.

| Mode and trial | Intake elapsed (s) | Running polls | Poll p95 (ms) | Poll max (ms) | Ordinary head max (ms) | Final receipt (ms) |
|---|---:|---:|---:|---:|---:|---:|
| Poll 1 | 1.329 | 256 | 0.161 | 0.224 | | 0.236 |
| Head 1 | 1.573 | 177 | 0.132 | 0.169 | 594.406 | 0.180 |
| Head 2 | 1.325 | 175 | 0.141 | 0.198 | 349.278 | 0.224 |
| Poll 2 | 1.299 | 249 | 0.188 | 0.267 | | 0.270 |
| Poll 3 | 1.365 | 262 | 0.169 | 0.423 | | 0.275 |
| Head 3 | 1.280 | 174 | 0.118 | 0.384 | 321.965 | 0.153 |

All start replies reported the expected committed working head; all final
receipts matched the received revision, and the working head stayed
unchanged. One restore per mode matched the original file checksum.
The observed polling tails were below half a millisecond in both
modes. Ordinary head reads retained isolated stalls during the same
transactions. The observed head returned at start is a snapshot, while
the terminal receipt includes the storage-health check. This comparison
demonstrates responsiveness of the status interface in this workload;
it does not establish a bound on live repository reads or disk latency.

### Live head observation during a held storage floor

At `ceb1fb2`, a Linux x86-64 release run compared `head` and `try_head`
during background native intake. The fixture used 48 MiB of seeded
opaque bytes and produced a 50,375,833-byte portable delta. Each trial
used a fresh replica and a private copy of the complete transfer cache.
The service was polled over its local pipe with 5 ms between cycles.
Head latency includes successful and busy replies. The one-minute load
average was 11.19 at the start and 10.43 at the end.

| Trial | Request | Intake (s) | Live heads | Busy replies | Request p95 (ms) | Request max (ms) | Busy reply max (ms) |
|---|---|---:|---:|---:|---:|---:|---:|
| 1 | Head | 1.574 | 216 | 0 | 0.417 | 378.570 | |
| 2 | Try head | 1.531 | 213 | 69 | 0.308 | 10.472 | 0.151 |
| 3 | Try head | 1.590 | 226 | 67 | 0.299 | 14.310 | 0.158 |
| 4 | Head | 1.668 | 226 | 0 | 0.462 | 401.637 | |
| 5 | Head | 1.949 | 215 | 0 | 0.406 | 745.388 | |
| 6 | Try head | 1.521 | 205 | 76 | 0.330 | 10.506 | 0.202 |

Every successful head observation returned the unchanged working
revision. Every intake receipt reported the incoming revision, and one
restore per mode matched the original file checksum. The observed head
request tails fell from 379–745 ms to 10–14 ms, with 67–76 retryable
busy replies per try-head run. Those busy replies did not supply a
live head. This experiment measures local responsiveness and the
availability tradeoff. It establishes neither a bound on storage
latency nor a speedup of native intake.

### Explicit recovery of the Garden native archive

At `194ed01`, a Linux x86-64 release run imported the Garden BIMopen
2027 sample into a new replica and injected `ENOSPC` while publishing
the completed witness. The native database contained the proposed
archive. The two measured CLI calls used the same explicit 32 MiB
per-object allowance.

| Native input bytes | Restored records | Repository database bytes | Inspect elapsed (s) | Inspect peak RSS (MiB) | Recover elapsed (s) | Recover peak RSS (MiB) |
|---:|---:|---:|---:|---:|---:|---:|
| 67,112,960 | 1,417 | 159,420,416 | 2.76 | 132.47 | 7.07 | 172.72 |

Recovery revalidates the candidate before publishing, so its time
includes a second preparation. Initial import, fault injection,
independent comparison, and final export are outside the measured
calls. The source database, witness and archive checksums stayed
unchanged. Reimporting the restored archive against the independent
control revision reported canonical record equality. This was one
trial. The Villa Aurora input available for the next trial required
database recovery before read-only import, so the intended paired
series did not complete.

A follow-up at `8567f9d` recovered a disposable byte copy of the
Villa Aurora input using the same redb 4.3.0 as the host checkout.
After closing the database, Versions opened the copy read-only
and archived it. Export reconstructed 1,904 records, and reimport
against the exact retained revision reported an unchanged
projection. The original sample checksum was identical before
and after the probe. This qualifies the prepared copy as input
for a future recovery measurement. No elapsed time from this
copy-preparation probe is included in the benchmark.

At `fd07126`, four Linux release trials alternated the prepared
Villa Aurora copy and the original Garden archive. Each used a
fresh repository, the same injected witness-publication failure,
and the same 32 MiB per-object allowance. Timed calls exclude
preparation of the Villa Aurora copy, import, injection and the
final independent comparison.

| Trial | Archive | Restored records | Inspect (s) | Inspect peak RSS (MiB) | Recover (s) | Recover peak RSS (MiB) |
|---:|---|---:|---:|---:|---:|---:|
| 1 | Villa Aurora | 1,904 | 0.64 | 29.77 | 1.57 | 34.78 |
| 2 | Garden | 1,417 | 5.16 | 132.18 | 13.32 | 172.83 |
| 3 | Garden | 1,417 | 5.23 | 132.13 | 14.00 | 172.89 |
| 4 | Villa Aurora | 1,904 | 0.60 | 29.98 | 1.62 | 34.69 |

Garden's database occupied 159,420,416 bytes. Villa Aurora's occupied
12,603,392 bytes. The one-minute system load average ranged from
19.31 at the start to 22.73 at the end. The recovered head matched
the unfaulted control and every restored archive matched its exact
native projection. The original samples and the quarantined source
databases and witnesses were unchanged by recovery. These results
characterize these two archives under concurrent system load.
They do not establish a general latency bound or a speed comparison
against the earlier single trial.

### Verified 64 MiB opaque WebUI download (2026-12-30)

A Linux x86-64 release run tested the verification-budget adjustment on
top of `a6ba847`. One local HTTP server served three sequential requests
for the same retained 64 MiB revision while the working head pointed
to the 64 MiB + 1 byte revision. The fixture used seeded synthetic
bytes. Each successful response reported the exact length and the
streamed body matched the expected SHA-256. Completion time includes
the client checksum.

| Request | Headers received (s) | Completion (s) |
|---|---:|---:|
| 1 | 1.307 | 1.464 |
| 2 | 1.338 | 1.600 |
| 3 | 1.411 | 1.595 |

The larger revision returned HTTP 413 in 0.360 s without an attachment
response. Peak server RSS was 147,552 KiB. One-minute load averages
were 15.17 before and 14.68 after the requests. This measures the
local server and checksum client without browser rendering or WAN
transport. Server RSS includes repository caches and temporary
verification allocations. The test did not measure browser memory.

### Exact revision verification on two native sample branches (2026-12-30)

A Linux x86-64 release run at `b17cfdd` imported disposable copies of
Casa and Garden into independent branches in one LocalDraft replica.
Each verification opened the same replica in a fresh CLI process.
All six calls used a 32 MiB per-object allowance. Wall time includes
process startup, and peak RSS is per process.

| Selection | Trials (s) | Peak RSS (KiB) | Verified objects | Verified object bytes |
|---|---:|---:|---:|---:|
| Exact Casa revision | 0.03 / 0.01 | 20,256 / 20,400 | 1,651 | 290,753 |
| Exact Garden revision | 0.24 / 0.25 | 73,980 / 74,124 | 2,839 | 47,404,418 |
| Entire replica | 0.24 / 0.26 | 74,036 / 73,936 | 4,480 | 47,694,487 |

Trial order was Casa, full, Garden, Garden, full, Casa. One-minute
load averages were 9.95 at the start and 9.39 at the end. Exact
verification returned only the requested revision; full verification
returned both branch heads and both revisions. The native samples
were used only as local test inputs. Both original archive checksums
and both retained branch heads matched before and after the test.

The Garden closure accounts for almost all verified bytes, so selecting
it yields little wall-time improvement on this fixture. Selecting Casa
avoids that unrelated payload. The comparison measures local integrity
inspection of raw records, with no geometry regeneration, remote
replication or native editor application.

### Partial grouped comparison with 100,000 input meshes

A Node.js 22.22.1 microbenchmark drove the viewer's grouped comparison
directly. Two partial input scenes each held 50,000 single-mesh elements
with stable keys. Exactly 500 geometries changed. Mesh data was prepared
before timing. The measured interval covered the asynchronous
`finish` operation, including its event-loop yields, with a counting
output callback. Ten measured runs per variant followed two warmups,
with alternating order. Each run verified 500 modified elements,
49,500 unchanged elements and 500 previous meshes.

| Comparison path | Median finish | Observed range |
|---|---:|---:|
| Baseline at `d370a5f` | 351.5 ms | 287.0–580.1 ms |
| Direct match for pairs with one mesh each | 152.6 ms | 125.9–259.9 ms |

The direct path compares mesh keys without constructing transient lookup
data. This synthetic measurement excludes collection, parsing, network,
GPU upload and rendering. It does not represent browser interaction
latency or a complete large BIM model.

### Independent-floor storage scale repeat

The locked offline Linux x86-64 release example `bimv-core/local_scale`
was rerun at `ecf965b53cc2b9b91ab48404e461a03c1217ea8c`. The built
executable SHA-256 was
`9f3123ac9a0c2d726faad902aff714049ae31ba56a7e45ce7777d3e642b0c38a`.
Each size ran in a separate fresh repository with the independent floor
enabled and twenty point edits. Each edit checked its old and new values
at the corresponding exact revisions. Commit timing excludes generation
of the initial input vector. Peak RSS and wall time cover the full
process, including construction and cleanup.

| Records | Initial commit (s) | Edit median (ms) | Edit p95 (ms) | Max model object reads/edit | Peak RSS (MiB) | Whole process (s) |
|---:|---:|---:|---:|---:|---:|---:|
| 100,000 | 1.152 | 8.029 | 8.961 | 69 | 60.16 | 1.34 |
| 1,000,000 | 17.882 | 10.282 | 22.078 | 73 | 442.89 | 18.43 |
| 10,000,000 | 226.873 | 10.333 | 13.059 | 81 | 2,167.22 | 229.15 |

The largest run inserted 20,000,001 native objects in its initial
commit. Its database had an apparent length of 4,294,971,392 bytes and
retained redo occupied 2,200,122,680 bytes. The maximum new canonical
object bytes per single edit was 4,848. Model object reads exclude native
database page I/O. The temporary repositories and executable were removed.

The 10-million-record initial commit took longer than the historical
155.084 s measurement above, while peak RSS was lower. These are separate
runs on different source revisions and machine conditions. A paired run
would be needed to attribute either difference to code. This repeat uses
synthetic opaque 16-byte values and does not qualify geometry, full
repository verification, recovery, exchange or native BIM session latency.

### Paired independent-floor comparison at one million records

The one-million-record example was rebuilt offline from `07b9b056` and
the `ecf965b` source state, then run in alternating order on the same
Linux host. The benchmark bodies use the same workload and measurement
boundaries. Each run used a new repository and performed twenty point
edits with historical and current value checks. The release executable
SHA-256 values were respectively
`4e665ba36979be0764d8f8e80b2a1f3dc7301a6ff78c574db5aa30ae90a76a34`
and `9f3123ac9a0c2d726faad902aff714049ae31ba56a7e45ce7777d3e642b0c38a`.

| Run order | Revision | Initial commit (s) | Point edit median (ms) | Point edit p95 (ms) | Peak RSS (KiB) |
|---:|---|---:|---:|---:|---:|
| 1 | Historical | 19.529 | 8.071 | 9.200 | 650,552 |
| 2 | Current | 13.784 | 8.616 | 9.746 | 453,272 |
| 3 | Current | 12.919 | 7.618 | 8.612 | 453,500 |
| 4 | Historical | 16.804 | 9.426 | 14.974 | 650,844 |
| 5 | Historical | 28.001 | 24.120 | 38.160 | 650,944 |
| 6 | Current | 27.258 | 27.118 | 37.631 | 452,820 |

The median initial commit was 19.529 s for the historical executable
and 13.784 s for the current one. Median peak RSS decreased from
650,844 KiB to 453,272 KiB. Large variation in the last two runs is
retained as observed. The pair comparison did not reproduce a slower
initial commit at one million records. This is not a paired measurement
at ten million or a breakdown of the changes responsible. No concurrency,
geometry, recovery or storage-fault claim follows from these runs. The
historical snapshot, binaries and repositories were removed.

### Paired independent-floor comparison at ten million records

The same two release executables were rebuilt reproducibly and run
sequentially on the same Linux host. The current executable ran first.
Each process used a fresh repository and verified twenty point edits
against the original and new revisions. Both created 20,000,001 native
objects in the initial commit.

| Revision | Initial commit (s) | Point edit median (ms) | Point edit p95 (ms) | Max model object reads/edit | Peak RSS (MiB) | Whole process (s) |
|---|---:|---:|---:|---:|---:|---:|
| Current | 249.846 | 9.163 | 10.816 | 81 | 2,167.25 | 252.43 |
| Historical | 321.545 | 8.349 | 9.803 | 95 | 4,153.48 | 323.13 |

The current initial commit was 22.3% shorter and peak RSS was 47.8%
lower in this pair. Median point edit latency was 9.8% higher. Each
row is one observation and run order was not reversed, so the difference
is evidence about this controlled comparison, not a causal breakdown.
The fixture is synthetic. The test did not verify full graph traversal,
recovery, networking or geometry. Both repositories, the historical
source snapshot and the disposable build were removed.

### Full Linux verification after a ten-million-record load

The opt-in `local_scale 10000000 --verify` run at `8e0b0c7` inspected
the complete synthetic LocalDraft repository after the initial commit and
twenty point edits. It checked the report against 21 retained
transactions, 21 revisions, 20 parent edges and 10,000,020 blobs. The
verification budgets were explicitly raised to 25 million objects,
16 GiB of logical bytes and one hour. Production defaults were unchanged.

| Initial records | Verified objects | Verified canonical bytes | Initial commit (s) | Full verification (s) | Whole process (s) | Peak RSS (MiB) |
|---:|---:|---:|---:|---:|---:|---:|
| 10,000,000 | 20,000,678 | 1,060,077,821 | 401.641 | 576.259 | 979.98 | 2,167.70 |

The native verifier used a disk-backed redb summary
index. One in-flight sample showed an apparent scratch size of
2,155,876,352 bytes; it was not a peak disk measurement. The corpus,
scratch state and build were removed. The release executable SHA-256 was
`f860e2ec52a0dbda67698b8f34d8a8a0e650789017288ba53334355d8e070669`.
Clippy passed for the benchmark example, and the same executable passed
a 100-record verification smoke run.

This was a separate run under ordinary host load. Its initial commit
time is not directly comparable with the paired run above. This phase
checks full native repository integrity. It does not measure backup,
restore, exchange, signed replay or BIM geometry.

### Verification summary cache sizing at one million records

A disposable experimental build from `03df641` changed only the full
snapshot verifier's redb summary-cache setting from 16 MiB to 256 MiB.
The selected-revision verifier was unchanged. Each run created a fresh
repository with one million synthetic records and twenty point edits,
then ran full verification. Both cache sizes reported the same
2,000,589 objects, 106,067,581 canonical bytes and 21 revisions.

| Run order | Summary cache (MiB) | Full verification (s) | Whole process peak RSS (MiB) |
|---:|---:|---:|---:|
| 1 | 16 | 40.171 | 443.79 |
| 2 | 256 | 27.170 | 473.17 |
| 3 | 256 | 24.753 | 473.21 |
| 4 | 16 | 37.409 | 443.63 |

Median verification time decreased from 38.790 s to 25.962 s, while
median whole-process peak RSS increased by 29.5 MiB. Whole-process peak
RSS includes both commit and verification and is different from the
cache capacity setting. This is a small Linux experiment under ordinary
host load, not a ten-million-record or low-memory-platform result. The
production default was unchanged. The two builds and their corpora
were removed.

### Directory tree sizing reference

A disposable Git 2.53.0 repository used 100,000 synthetic report paths.
The fixture replaced the same one file in a flat tree and in a tree with
100 directories of 1,000 files each. Every other file retained the same
content. Sizes are uncompressed tree bodies reported by `git cat-file -s`.
They exclude blobs, compression, pack deltas and transport overhead.

| Layout | New tree objects | New tree bytes |
|---|---:|---:|
| One directory with 100,000 files | 1 | 4,500,000 |
| Root with 100 directories of 1,000 files | 2 | 48,600 |

The grouped layout reused 99 sibling directory trees. This reference
isolates the effect of directory width on rewritten metadata. It does
not measure BIMopen Versions, transfer latency or the size of a packed
Git transfer.

A separate in-memory prototype used typed directory and artifact edges,
a legacy parent and two artifact identities sharing a 100,000-record
synthetic model. The verified base had 100,009 distinct objects. Changing
one README required four new objects totaling 523 bytes in the disposable
JSON encoding. The delta walk encountered five edges and reused the
already verified model directory. Full traversal of the reconstructed
receiver matched the expected object set. A missing README payload and
a directory edge pointing to a blob were both rejected. This prototype
measured closure and object reuse. It did not use the production codec,
database, receive transaction or network.

#### Experimental Rust directory encoding

A release harness at `12a8fa8` exercised the standalone encoding
without the native storage backend. The flat case contained 100,000
entries named `report-NNNNNN.txt`. The grouped update encoded one
directory of 1,000 reports and its parent with 100 child directories.
Each comparison checked that exactly one entry changed. Each decode
recovered the exact input directory. Numbers are medians of seven
in-process observations per directory.

| Directory | Encoded bytes | Encode | Decode | Compare |
|---|---:|---:|---:|---:|
| 100,000 report entries | 8,300,038 | 11.010 ms | 72.211 ms | 9.792 ms |
| 1,000 report entries | 83,038 | 0.030 ms | 0.342 ms | 0.026 ms |
| 100 child directories | 6,738 | 0.003 ms | 0.030 ms | 0.002 ms |

The grouped update re-encoded 89,776 bytes of directory metadata.
Each encoded entry includes the display name and its supplied key.
The fixture used equal ASCII names and keys, synthetic content IDs,
and no payload loads. The timers exclude content-ID calculation,
compression, database I/O and network transfer. These measurements
do not qualify the persistent format or establish a production
directory size limit.
