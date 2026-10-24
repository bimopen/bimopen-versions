<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Bounded native-record comparison and explicit adoption

`gitb_bimopen::repository::session::comparison` extends a validated `NativeEditSession` with complete owned raw-record changes and an explicit in-memory cursor advance. It supports local draft repositories, native codec version 2 and adapter projection version 1. It does not merge branches, write model data, authenticate edits or provide an editor subscription.

## Prepare, consume, adopt

The public entry points are:

```rust
pub fn prepare_comparison(
    &self,
    target: ContentId,
    state: NativeState,
    limits: ComparisonLimits,
) -> Result<PreparedNativeComparison>;

pub fn adopt_comparison(
    &mut self,
    prepared: &PreparedNativeComparison,
) -> Result<AdoptionReport>;
```

Open a [native session](INCREMENTAL-NATIVE-SESSIONS.md) on a completely validated baseline, select an immutable target revision, and prepare the comparison. The baseline may be historical; preparation does not require that target to be the current selected branch head. No ancestry relationship between the revisions is established.

`PreparedNativeComparison` exposes:

| Method | Result |
|---|---|
| `raw_events()` | Every changed native key, in `RecordKey` order, with optional exact before/after values |
| `report()` | Full raw/element change counts and bounded display samples in the existing `DiffReport` shape |
| `work()` | Completed structural, probe, envelope and staging counters |
| `target()` | Diagnostic native-record totals and revision for the validated result |

Each `RawRecordChange` has `key`, `before` and `after`. A present `NativeComparisonValue` provides borrowed `raw()` bytes and the `commitment()` of its complete projected core envelope. Present empty bytes differ from absence. Unknown metadata, binary resource keys, Family records and Journal bytes remain exact. The producer owns these changed envelopes; it does not return a complete materialized target snapshot.

Consume the complete result before acknowledging it through `adopt_comparison`. Preparation leaves the cursor unchanged. Dropping a result is cancellation and releases its reservation. Adoption changes only the session's cached native summary and private revision/depth evidence; the repository's model head and storage witness are unchanged. Consumer/editor effects are external to this API and are not rolled back by a failed adoption.

Adoption requires the originating session association, exact private base summary/evidence, healthy supported storage/profile, and a final observed selected branch head equal to the prepared target. Another session with identical public IDs cannot adopt the token. A nontrivial successful adoption makes its old base stale. Equal-revision adoption still runs all guards and can replace private evidence; it has no unconditional idempotent-repeat promise. `AdoptionReport` returns `base_revision`, `target_revision`, `observed_branch_head` and `changed_cursor`. These are observations at the checks, not continuous freshness or exclusive branch ownership.

## Native validation and Saved/Recovered meaning

The ID-only [tree comparison](INCREMENTAL-COMPARISON.md) discovers changes from the exact private baseline. Changed envelopes are independently loaded, hash/projection checked, bound to their namespaced key and checked against the structural event commitments. A changed manifest, foreign/misbound envelope, incompatible codec or deletion of mandatory format/version/header metadata is rejected. Totals are updated from exact before/after bytes; inherited maxima remain conservative upper bounds.

Every touched numeric ID is checked across Element, Type and View on both sides, rejecting duplicate saved placement. `NativeState::Saved` compares those saved values. `NativeState::Recovered` additionally applies the Journal overlay: a nonempty journal value replaces the saved value, an empty present journal entry is a tombstone, and absence leaves the saved value visible. A saved placement move with identical bytes can therefore have two raw changes and zero effective element changes; a saved edit masked by an unchanged journal overlay can likewise leave the recovered element unchanged.

Raw events always include all changed namespaces regardless of `NativeState` or sample count. State affects effective element counts/previews. Numeric IDs are reported as decimal strings; kind previews remain UTF-8 bounded with explicit truncation flags. None of this proves permanent object identity, geometry correctness, dependency completeness, document lineage or editor undo semantics.

## Independent bounds and counters

`ComparisonLimits` supplements the session's adapter and pending-operation limits:

| Field | Default | Scope |
|---|---:|---|
| `core` | `tree::ChangeLimits::default()` | Five independent structural comparison caps |
| `max_point_reads` | 100,000 | Logical native record lookups, including absent and repeated probes |
| `max_envelope_bytes` | 64 MiB | Cumulative accepted complete projected envelopes, including repeated copies |
| `max_staged_bytes` | 64 MiB | Cumulative logical staging charges, including discarded intermediate data |
| `max_touched_ids` | 10,000 | Distinct changed Element/Type/View/Journal numeric IDs |
| `max_samples` | 100 | Display records/elements only; never truncates raw events or validation |

`ComparisonWork.core` contains the complete `ChangeReport`: `nodes_read`, `node_bytes`, `work`, `peak_pending_work`, `equal_subtrees_skipped`, `max_loaded_after_depth`, `max_positive_skipped_depth_shift`, `changes`, `added`, `removed` and `modified`. Its remaining fields are `point_reads`, `envelope_bytes`, `staging_bytes_charged` and `touched_ids`. A failed operation returns an error without a completed work report.

There is no probe deduplication cache in this producer. Besides changed-envelope loads, each touched ID requires up to six saved-placement probes across the two sides, or eight when the recovered journal overlay is included. Repeated payload copies and temporary probe objects are charged cumulatively. Staging also charges identity events, keys, owned raw changes, touched-ID entries and display metadata. Small display limits do not make large complete changesets cheap or permit partial adoption.

Before staging, the producer reserves its entire configured `max_staged_bytes` plus fixed prepared-object metadata in the same RAII ledger used by model batches. Even a small successful comparison therefore retains that maximum reservation until dropped. The ledger bounds one session's outstanding operation count/charged bytes; it is neither a global process cap nor an RSS measurement. Caller-owned data, allocator slack, parser and bounded key/framing scratch, storage caches and independently retained sessions remain separate. Underlying point-lookup tree reads and health-file work are not included in the structural comparison's node counters.

## Private evidence, depth and failures

Opening scans and validates the complete baseline in one pinned record traversal. The structural comparison also uses a pinned native transaction, but subsequent bounded point probes are separate reads tied to exact immutable revision/content IDs; the entire producer is not one long read transaction. Storage health/profile checks and adoption's branch-head observation do not prevent later concurrent publication.

Private depth evidence bounds skipped unchanged structure. Loaded target depths and positive skipped-depth shifts derive a conservative target bound, limited to depth 256. Unknown inherited depth with skips, or a conservative bound above the limit, refuses preparation even when the actual target might be valid. There is no hidden complete target scan. A caller may explicitly drop the session and fully validate a selected revision in a new opening. Public report fields cannot manufacture private validation evidence, and this comparison does not populate the native writer's intrinsic-height cache.

Storage/profile failures retire the session. Its private opening captures the project and full supported local-draft format, including DAG and reference-event capabilities. Enabling another capability retires an existing session even when its public base role remains local draft, and requires a new supported complete opening. Detected integrity or missing-content failures likewise invalidate cached evidence. Budget failures and rejected target envelopes do not acknowledge a new cursor. No partial producer result is exposed on error. Unread identity-skipped content is inherited from the private baseline assumptions; this operation is not fresh full retained-closure verification.

Sessions now borrow `&Repository` without changing its configured draft limits. Effective request caps intersect session limits with `Repository::draft_limits()`. Model-batch commits retain their separate exact transaction-retry contract. Their early retained-receipt lookup checks the session's full captured project/format expectation in the same pinned read through `retained_draft_receipt_capabilities`; the general historical `retained_draft_receipt` API keeps its role-only inspection contract. Fresh writes and a racing exact retention recheck the local-draft role and full captured capabilities inside the core writer transaction. Comparison adoption is a different operation and supplies no durable write receipt.

## Owned reference-index adoption

The separate [indexed native facade](INCREMENTAL-REFERENCE-INDEX.md) stages a recognized-reference transition from this producer's complete private raw delta and advances both owners together on explicit adoption. It accepts only clean Saved states, preserves exact native association/evidence/head guards, and consumes every successful indexed token, including same-revision adoption. Its new `IndexedComparisonLimits` uses 32 MiB native staging by default so the separate unchanged 64 MiB index reservation fits the unchanged 128 MiB pending ceiling when no other preparations are retained. The ordinary producer and its limits remain available as described above. Neither facade supplies automatic following, durable consumer acknowledgments, semantic validation or an editor event log.

## Remaining scope

Full native import/export, complete snapshot diff and default persistent integration profile 1 retain their whole-snapshot paths. The separate [profile-2 clean-saved integration workflow](INCREMENTAL-INTEGRATION.md) reuses private native endpoint proofs and one complete base validation to prepare bounded whole-record plans, retain explicit decisions and atomically publish an unvalidated result. The separate [DAG integration profile 3](MERGE-DAG.md) additionally retains true model parents after explicit capability migration; it inherits the same private native comparison boundary. These integration workflows are distinct from this two-way producer/adopter: preparing or adopting a comparison itself writes no model and performs no merge. Reusable integration sessions retain their base proof; cold-open helpers and each separate CLI invocation repeat complete base validation. Editor feeds, automatic following, semantic integration, permanent identity, shared review and missing-content synchronization remain unfinished.

The [native comparison measurement](benchmarks/native-comparison-2026-10-23.json) records one synthetic local process at each of 100k, 500k, 1M and 10M initial Elements, with 101 serial fixed-baseline preparations per state. At 10M, the six-row raw delta has Saved p50/p95 4.051/4.966 ms and Recovered p50/p95 4.670/6.768 ms after complete baseline validation. Every size has complete initial/final generated-row/hash/count checks and both full-diff oracles outside the producer timers. Complete opening, import, full loads/diffs, adoption and retry costs are separate; whole-process RSS includes the materialized oracle snapshots. These observations are neither a latency guarantee nor CPU-parallel, geometry, editor, arbitrary-edit or production qualification. [Benchmark results](BENCHMARKS.md) provide the full method and boundaries.
