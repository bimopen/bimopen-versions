<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Consolidated benchmark results

Updated 2026-10-23. This report collects the available measurements without treating different workloads as equivalent. The source JSON files retain full precision and provenance. Times in the tables are rounded; MiB means 1,048,576 bytes and GiB means 1,073,741,824 bytes.

The completed reports below distinguish unattributed local storage, full-history maintenance, signed **proposal retention without model application**, and actual signed model application. The last workload includes a measured **10,000,000-element** run, or 10,000k; its results are not extrapolated from the one-million-element runs.

## Conditions and interpretation

All completed reports declare release-mode Rust 1.99.0 builds on Linux x86-64 and local native storage. They are exploratory single runs per size with a synthetic model of 16-byte opaque element values. Sample medians and p95 describe edits within those runs; they are not repeated-run confidence intervals or production regression thresholds.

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

## Reproduction and budgets

```sh
cargo build --release -p gitb-core --examples --locked
cargo run --release -p gitb-core --example local_scale -- 1000000
cargo run --release -p gitb-core --example maintenance_scale -- 1000000
cargo run --release -p gitb-core --example authority_scale -- 1000000
cargo run --release -p gitb-core --example signed_scale -- 10000000
```

These commands run the current checkout. Reproducing an older measurement also requires its recorded implementation snapshot; the older files do not all capture a complete executable/source-file map.

Use a qualified local filesystem with enough capacity for the model, immutable history, independent backup, restored copy, and verification scratch data. A fresh run may differ with hardware, operating-system cache state, concurrent load, history, and source revision. Record those conditions and the executable/source hashes with new results.

Benchmark-specific unsigned bulk-load and maintenance budgets can exceed defaults. They must be disclosed; they do not widen the signed opaque-edit profile's fixed input limits. The ten-million-element signed run requires explicit larger inspection counts because native CAS objects include both element blobs and tree nodes.

`--max-bytes` bounds aggregate authoritative inspection/backup data. The separate `--max-scratch-bytes` controls generated keys plus canonical object bytes in each transient realization-verification overlay; it does not spend a remaining authoritative-data quota. The default overlay budget is 64 MiB, and pending-entry limits still apply. This is not a total RAM cap: allocator/map overhead, fetched inputs, descriptor decoding, policy snapshots, native repository caches, and sequential 16 MiB disk-backed scratch-cache stages have separate costs. Pending-entry limits constrain the number of overlay allocations; the byte allowance is not a total RSS limit. See [inspection budgets](BACKUP-AND-INTEGRITY.md) and [local signed realization](SIGNED-REALIZATION.md).

The evidence supports incremental storage and bounded local cryptographic/evidence workflows for the measured synthetic workloads. Commercial model capacity, long histories, geometry/view performance, mobile/browser durability, network collaboration, and failure behavior require their own [qualification](IMPLEMENTATION.md).
