# Incremental recognized-reference index

SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
SPDX-License-Identifier: AGPL-3.0-or-later

This experimental Rust API maintains the existing [recognized reference profile](NATIVE-REFERENCES.md) after bounded native-record edits. It advances the incremental editor foundation and inspectable-consequence subset of MRG-05, DUR-04 and PER-01. It does not establish complete dependencies, permanent identity, geometry validity or the complete requirements of those clauses.

## Ownership and publication

`repository::session::indexed::IndexedNativeSession` owns a `NativeEditSession` and the corresponding diagnostic index. Opening feeds a provisional index builder during one complete pinned native-validation traversal of the same immutable revision. Native envelope validation and recognized-reference parsing retain their independent work and limits. Both native-limit families are intersected. The facade derives project/revision from private completed validation, requires clean Saved state and rechecks captured storage capabilities after index construction before exposing either owner. Initial opening is a full operation; no constant-time opening claim is made. The index lives in session memory and is rebuilt on reopening; it adds no authoritative table, durable index format or native-file migration.

Index initialization or parsing failure is retained privately, and all further index work stops. The existing bounded native traversal still finishes so native format, version, manifest, envelope, count and storage-capability errors keep their precedence. Clean Saved refusal also precedes a deferred index error. Sorting/building happens only after successful native validation; a final health/capability check follows it. Failure exposes no partial session or index. Ordinary unindexed native opening keeps its existing dirty-archive support.

There is no mutable escape to the underlying native session and no caller-supplied index, public summary or serialized graph can replace the owned roots. The initial facade exposes bounded ordinary batch preparation/publication, point reads, pending usage and borrowed index queries. Comparison adoption, rebase, automatic branch following and editor feeds are separate unfinished integrations. Existing unindexed sessions remain available independently.

A private preparation observer receives the original raw changes only after the native batch has passed exact preimage, placement, native envelope, aggregate count/byte, request and capability checks. The index parses the replacements and stages a complete persistent update before any model write. Deletion keys remain exact; they are never reconstructed from projected hash identifiers. Dirty journal/header state is refused.

The prepared native request and private index roots share session association and operation lifetime. The facade reserves index work in the native outstanding-operation ledger before parsing. Fresh native success acknowledges the exact guarded request, then swaps already prepared roots and the matching revision without fallible I/O or index construction. Rejection preserves the previous roots/cursor. Storage uncertainty retires normal session access until verified reopening; a cached summary is not a health certificate.

Exact retained retries use the original native request and retained transition verification. They return the historical receipt without applying an older index or rewinding the current cursor. A fresh operation cannot publish with a consumed or foreign patch. Read-only index access checks health and captured format when borrowed; it reports its exact immutable source, rather than continuous selected-branch freshness.

## Incremental work

The index stores per-source parsed facts, a local numeric-ID node map, and a reverse map ordered by target, source and occurrence. Distinct collection occurrences remain distinct even when their target/path coincide. All unsupported observations are retained under explicit storage/observation caps; they are not inferred from arbitrary integers.

Initial construction uses bounded temporary ordered maps and an initial reverse-edge sort, then builds balanced immutable trees in linear time from ordered rows. Initial parsing and issue classification still inspect the complete input. Later edits use AVL path copying and shared facts. They do not clone a complete map, globally sort edges or reparse unchanged records. All source removals precede replacements, allowing atomic Element/Type/View placement changes under the same exact local ID.

Old changed-source outgoing edges are removed from issue totals, replacements are classified against the final node map, and changed target presence/kind revisits the relevant incoming neighborhoods. Thus target removal or a kind change updates problems in unchanged source records. A raw or placement change that preserves target presence/kind does not scan unchanged incoming edges. Work grows with the declared records, their recognized outgoing occurrences, affected incoming occurrences, old/new unsupported facts and tree paths. A target with very large affected fanout can exceed its explicit update allowance; failure occurs before model publication.

`PreparedIndexedBatch::index_work()` reports parsed replacement records, aggregate MessagePack parser work, copied tree nodes, edge visits, old/new unsupported-observation visits and cumulative charged bytes. Edge visits include distinct removal, insertion and classification passes; they are not a count of unique dependencies. These are work observations, not latency or RAM guarantees.

## Queries and scope

`ReferenceIndex::summary()` reports exact indexed node/edge and missing/wrong-kind/unsupported totals for the retained recognized profile. Both `complete_reference_coverage` and `semantically_validated` remain false. The index is diagnostic data and is never accepted by a writer as native or semantic validity evidence.

`dependents(target, max_samples, max_output_bytes)` obtains an exact direct occurrence count from subtree ranks and copies at most the requested sample in target/source/occurrence order. Zero samples retain the exact count. This query does not scan complete fanout merely to count it. Its byte cap covers logical owned result entries and key copies; it is not a serialized JSON or process-RSS bound. It does not plan transitive deletion/cascades.

`visit_nodes` and `visit_edges` are explicit full diagnostic traversals with caller callbacks. Callback output is provisional until the traversal succeeds; caller output allocation and cancellation are the caller's responsibility. There is no maintained public global issue-sample list. Exact global issue totals and per-target incoming samples avoid full resampling on every edit. Older complete-audit diagnostic samples can depend on traversal order; byte-identical sample selection across these APIs is not promised.

## Limits

`IndexLimits` defaults to 512 MiB logical retained index storage, 64 MiB cumulative new update allocations, one million affected edge visits, one million old/new affected unsupported-observation visits, one million retained unsupported observations and eight GiB cumulative opening allocations (saturated at the addressable `usize` maximum on narrower targets). Recognized parser, native record, element, edge and kind limits remain separate. The reference audit's `max_diagnostics` display-sampling limit does not discard index facts; index observation/storage limits apply instead.

Opening, per-call allocation, retained storage and outstanding native work are different allowances. Charged storage includes inline tree nodes, owned keys and retained facts. Update charges include new facts, temporary change metadata, copied keys and all newly allocated path/rotation nodes, even transient ones. Opening charges include staging rows and final trees. Allocator overhead, spare collection capacity, Arc control blocks, stack, repository caches and caller-owned inputs are outside these logical counters.

Outstanding preparations share old immutable nodes. Each root set obeys the retained-index bound; operation-count ceilings additionally bound how many facade-owned historical root sets can remain pinned. The pending-byte ledger reserves the declared full update allowance per preparation, rather than claiming to charge every shared old byte again. `ReferenceIndex` exposes no public root-cloning API. Dropping a long-lived stale preparation can reclaim a much older shared root set in O(retained index size), separately from fresh commit work; this is bounded by retained storage/root-count limits, not that preparation’s new-allocation allowance. A successful prepared token can remain available for exact retries after its patch is consumed; its reservations remain until drop.

The native and index families do not silently widen configured writer/native limits. Physical allocation failure, platform durability, long-history behavior, real model semantics and full-scale capacity still require their own qualification. Earlier inspector/session [benchmarks](BENCHMARKS.md) retain their named commits and scopes. The separate [maintained-index scale qualification](benchmarks/native-reference-index-2026-10-24.json) measures the preceding two-pass implementation and bounded updates through 10M synthetic saved objects under explicit limits. The single-traversal opening refactor retains full validation and sorting; its latency and RSS require separate measurement. Executed test and measurement evidence is recorded in [implementation status](IMPLEMENTATION.md).

## Reproducible qualification workload

The `native_reference_index_scale` example accepts one even saved-object count from 12 through 10,000,000. Its synthetic named records contain Level, WallType, OpeningType, Wall and Opening cohorts, duplicate header references, ordinary nonreference integers and one opaque one-MiB resource. They are reference-shaped native envelopes, not editor-loadable buildings or qualified geometry.

```sh
cargo run --release -p gitb-bimopen --example native_reference_index_scale -- 100000
```

The workload observes six cumulative states: baseline, a nonreference raw edit to the heavily referenced Level 1, one outgoing host change, Element-to-View placement of the same local ID and kind, a real target-kind change, and deletion of that target. It measures complete indexed opening, preparation and protected native commit separately. Both the actual kind change and deletion process the full affected incoming neighborhood under explicitly raised caps. The same-kind raw edit and placement require zero incoming-edge visits. A held older prepared operation is retried after later acknowledgements without rewinding the index or cursor.

Every state checks all saved nodes, every recognized occurrence, every reverse-reference ID and every actual native raw row. The raw oracle uses a complete pinned core traversal, strict projected-envelope/key decoding, exact expected bytes, unique projected IDs and the cardinality of the finite expected key set. It retains no second complete reference graph or native payload map. Its modular sum of per-row SHA-256 values is diagnostic evidence, not an authentication or membership proof. Separate formula generation in another implementation must agree before publishing measurements.

The example reports all native, parser, index, update, affected-work, build and pending limits. It probes unmodified defaults independently, and uses a separate zero-affected-edge preparation to verify refusal without changing head, index, cursor, witness or pending usage. That probe's full opening and destruction are separately timed, sequential with the main index. Output is JSON on standard output with progress phases on standard error.

Opening, complete oracles, previews, index preparation, native commit and historical retry are distinct phases. Full scans and previous operations warm ordinary OS/native caches; no phase implies cold storage. There is one raw observation per phase, with no latency percentile or multi-user claim. Peak memory must be measured over the whole native process, including initial staging, import, native caches, shared roots and all oracles; a later independent verifier is a separate process. Executed scale measurements require frozen source/binary identities and are recorded separately from this workload description.

## Executed scale evidence

The [complete benchmark results](BENCHMARKS.md) and [raw report](benchmarks/native-reference-index-2026-10-24.json) bind signed implementation `fa3a25aaaf801841408706fdcf570fb2e0367610`, 220 unchanged Rust/Cargo inputs, one release binary and three frozen measurement/verifier scripts. All four sizes (100k, 500k, 1M and 10M) complete all six states, every required raw-row/node/occurrence/reverse check, five acknowledged edits, the zero-affected-work refusal and historical exact retry. A separate independent implementation agrees with every state; final publication repeats the independent regeneration.

At 10M, the main configured two-pass opening takes 368.167 seconds. Ordinary edit preparation takes 0.878–1.387 ms and protected commit takes 23.156–31.070 ms separately. Kind change and deletion prepare in 3.147/3.096 seconds after 9,999,996 edge visits each; their commit-only observations are 25.761/26.764 ms. Whole native-process peak RSS is 14,836,532 KiB, including setup/import, caches, separate probe/main openings and complete oracles. It is not isolated index or steady-state memory.

These are single synthetic observations under explicitly raised limits with ordinary OS caches. Unmodified defaults refuse all four sizes. Full geometry, editor use, complete reference/resource/identity semantics, long retained history, other-platform runtime and production capacity remain unqualified. The raw report preserves all limits, individual phase timings and source/artifact commitments; earlier measurements remain unchanged.
