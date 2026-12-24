# Bounded local CPU execution

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

BIMopen Versions can hash independent replacement values concurrently inside the native model writer. Native reads, collision checks, tree updates, transaction records, durability and acknowledgment remain on the coordinator. Existing canonical request, BLOB, tree and revision bytes are unchanged. CPU scheduling neither creates author identity nor shared admission, and it does not distribute work over the network.

## Selection

Serial execution remains the default. A Rust caller can set a local handle policy before preparing or writing an operation:

```rust,ignore
repository.set_cpu_execution(bimv_core::CpuExecution::bounded(4)?);
repository.set_cpu_execution(bimv_core::CpuExecution::automatic());
repository.set_cpu_execution(bimv_core::CpuExecution::serial());
```

A bounded request accepts one to 32 participants, including the coordinator. Automatic mode captures available parallelism, capped at eight, when the policy is constructed; copying the policy preserves that choice through reservation and execution. Reconstruct and reconfigure it explicitly to refresh availability. WebAssembly uses serial fallback. The policy is local to the handle and is never stored in a project, request identity, archive or reference event. Reopening/recovery starts with serial policy.

The CLI exposes opt-in selection on value-writing commands:

```sh
bimv commit project.bimv --request changes.json --hash-workers 4
bimv bimopen import project.bimv exported.bimopen --hash-workers auto
bimv rebase apply project.bimv --genesis G --checkpoint W --request-json changes.json --completion-transaction TX --hash-workers 4
```

`--hash-workers 1` is the default. Invalid counts fail argument parsing before input or repository access. Other command paths retain their existing serial selection. This setting does not enable geometry processing, semantic replay, parallel full verification, concurrent native writers or a background service.

## Batches and private evidence

Sorted replacement changes are processed in groups of at most 4,096. Fewer than two present values, one participant or a batch below 1 MiB of raw replacement bytes retains the original serial path. Rust callers can explicitly adjust this byte threshold with `with_min_parallel_bytes`; a zero threshold is useful for measuring small-value scheduling overhead. Deleted values are not hashing jobs; a present empty value still has its exact BLOB identity.

Eligible work borrows immutable payloads without cloning them. Scoped workers compute independent SHA-256 hashes including the existing BLOB header. Only the private hashing module can construct a proof binding a digest to its borrowed bytes. The writer checks its association with the actual selected change and uses it only for the corresponding BLOB insertion; public content IDs and execution reports cannot bypass hashing. Stored existing content still undergoes exact collision/corruption checks.

Every started worker is joined before results are consumed. Results are consumed in original sorted order. A failed spawn recomputes that chunk on the coordinator; a panicked worker yields a structured failure after joins and no successful publication. Threads do not receive native tables, writer budgets, mutable tree facts or reference state. Exact retained receipt paths, stale-head checks and value preconditions precede bulk scheduling.

The hashing metadata reservation is conservatively 256 bytes per selected change plus 16 KiB, at most 1,064,960 logical bytes for a 4,096-change batch. Guarded rebase writers reserve it before allocating jobs/proofs/results and release it after dropping the batch. The same whole-operation deadline is checked before and after each batch. Payload input, native cache, allocator/runtime overhead and native thread stacks are outside that logical reservation; it is not an RSS bound. Cooperative limits cannot interrupt an individual SHA operation or blocking operating-system call. There is no detached work after a returned result.

## Observations and qualification

`WriteStats.cpu_hashing` adds execution-only observations: eligible batch count, values/bytes in batches with a successful additional worker, maximum successful worker spawns plus coordinator, and failed-spawn fallback count. Maximum participants does not prove simultaneous CPU overlap or speedup. All-zero observations mean no eligible hashing batch was scheduled; a fully failed-spawn batch can instead report one participant and fallback work. Retained retries report no bulk hashing. Older serialized write statistics deserialize with default CPU observations.

Tests compare serial/two/four-worker canonical roots, revisions, semantic write counters, complete payloads and raw archives through initial, mixed, paired and true multiple-parent writes. Failure cases preserve protected witnesses and canonical retained history. Guarded Applied replay also checks that a scratch cap can admit serial staging while refusing additional parallel metadata, and that raising the cap preserves the same exact history. Isolated tests exercise deletion versus empty values, thresholds, stable automatic choices, worker spawning failure, panic/join behavior and checked report aggregation. CLI tests verify actual worker use, identical persistent identities and zero-worker historical retries.

The new `parallel_write_scale` harness measures the complete protected initial commit separately from fixture construction, uncached transition verification, exact retry and a complete ordered payload oracle. Whole-process RSS includes all those phases. Measurements must use a frozen signed implementation and record serial/parallel modes, thresholds, actual participant/fallback observations and every requested model size. These checks and a microbenchmark do not establish native BIM, geometry, network or platform-runtime qualification. No speedup is inferred from the existence of worker threads.

## Executed implementation checks

At the independent-value hashing implementation checkpoint, the complete host workspace passes **996 tests with zero failures**, across 75 summaries. Twelve top-level cases remain intentionally ignored: eleven subprocess workers exercised by their parent fault tests and the native-vault mutation test, which was not repeated. The 16 additions over the 980-test CLI/cancellation checkpoint are nine isolated hashing/configuration/worker-failure tests, four public native serial/parallel equivalence and rollback tests, one guarded Applied scratch/identity test and two real CLI subprocess tests. The portable core/adapter suites pass **212/21 cases**, with no failures or ignores. All eight local formatting, strict host/portable lint, portable-suite, Windows GNU strict lint, Android ARM64 and portable WebAssembly checks pass. A retained-retry test uses its own complete-audit allowance after separately proving fresh serial success and parallel-metadata refusal at the same smaller cap. Target compilation remains separate from target-runtime qualification. No hosted CI, credential-store mutation or performance result is claimed by this implementation checkpoint; the frozen harness and subsequent measurements are separate evidence.

## Frozen-source observations

The [completed report](benchmarks/parallel-writes-2026-10-24.json) retains all sixteen cases from signed implementation `5ad9449` and 187 matching Rust/Cargo inputs. Every serial/parallel dataset has identical roots, revisions, semantic write counters and independently checked complete payload digests. At 10M sixteen-byte records, the protected serial/four-participant commits take 143.432/145.315 seconds; each creates 20,000,001 immutable objects. On one-GiB datasets, serial/four-participant commits take 20.957/17.478 seconds for 1,024 one-MiB values and 22.004/19.166 seconds for 16,384 64-KiB values. The automatic one-MiB-value observation uses eight participants and takes 16.961 seconds. The default-threshold automatic 100k tiny-value case schedules no parallel batch.

These are one raw observation per configuration. The [readable results](BENCHMARKS.md) separate complete protected commits from fixture construction, uncached transition reconstruction, retry and full ordered payload checks. Whole-process RSS includes all those phases: the 10M pair peaks at 7,750,236/7,750,424 KiB; it is not isolated worker or steady-state model memory. Ordinary OS caches and these synthetic short histories do not qualify native BIM, sustained throughput or other-platform runtime. Serial remains the default; this report records measurements without a default-policy change or a generalized acceleration claim.
