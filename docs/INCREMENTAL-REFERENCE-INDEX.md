# Incremental recognized-reference index

SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
SPDX-License-Identifier: AGPL-3.0-or-later

This experimental Rust API maintains the existing [recognized reference profile](NATIVE-REFERENCES.md) after bounded native-record edits. It advances the incremental editor foundation and inspectable-consequence subset of MRG-05, DUR-04 and PER-01. It does not establish complete dependencies, permanent identity, geometry validity or the complete requirements of those clauses.

## Ownership and publication

`repository::session::indexed::IndexedNativeSession` owns a `NativeEditSession` and the corresponding diagnostic index. Opening performs complete native validation, followed by a second complete pinned index-building traversal of the same immutable revision. Both native-limit families are intersected. The facade verifies project, revision, clean Saved state and captured storage capabilities before exposing the index. Initial opening is a full operation; no constant-time opening claim is made. The index lives in session memory and is rebuilt on reopening; it adds no authoritative table, durable index format or native-file migration.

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

The native and index families do not silently widen configured writer/native limits. Physical allocation failure, platform durability, long-history behavior, real model semantics and full-scale capacity still require their own qualification. Existing [historical benchmarks](BENCHMARKS.md) apply to their named commits and do not measure this index implementation. Executed test evidence is recorded in [implementation status](IMPLEMENTATION.md).
