<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Incremental clean-saved integration

BIMopen Versions's experimental `bimv_bimopen::workflow::incremental` path retains a complete three-way whole-record plan, explicit conflict choices and atomic local finalization. It uses native codec version 2 and unchanged adapter projection version 1, with a distinct integration-workspace profile 2. It does not provide permanent numeric identity, property/geometry/dependency validation, editor undo semantics, shared admission or network collaboration.

## Complete base once, bounded endpoints thereafter

`IncrementalIntegrationSession::open(&Repository, target, base, limits)` validates the complete base through the native-session boundary. It scans every native record and byte, checks hashes/projection/manifest, derives private accounting/depth evidence and temporarily retains bounded saved IDs for cross-table uniqueness. This is not constant-memory validation or a total-RSS bound.

The reusable facade fixes the actual repository association, target branch, base revision and limits privately. Its public methods are:

```rust
let integration = IncrementalIntegrationSession::open(
    &repository, target_branch, base_revision, limits,
)?;
let begun = integration.start(&start_request)?;
let inspection = integration.inspect(&workspace_name)?;
let decision = integration.resolve(&resolution_request)?;
let result = integration.finalize(&final_request)?;
```

The excerpt assumes caller-owned typed requests, a valid error-returning context and complete conflict handling; it is not a standalone application. `StartIntegration`, `ResolveIntegration` and `FinalizeIntegration` retain their existing explicit transaction/head fields. A session can operate on multiple compatible workspaces, but rejects a different base or target binding. It does not adopt endpoint revisions as its own new base and exposes no raw session getter or public constructor for private evidence.

Subsequent facade calls rederive bounded complete base-to-ours and base-to-theirs deltas and audit typed workspace history. They reuse the private complete base validation instead of materializing the three complete native snapshots at each step. Immutable endpoint probes have explicit bounds; the entire operation is not one long pinned read view. No CPU-parallel execution or fixed small-change latency guarantee is supplied.

The free functions `start_incremental_integration`, `inspect_incremental_integration`, `resolve_incremental_integration` and `finalize_incremental_integration` are cold-open convenience wrappers. Each independently opens a complete base before doing bounded endpoint/history work. Separate CLI processes use those wrappers and do not retain a reusable session across commands. The incremental flag therefore does not remove the complete-base cost of each CLI invocation.

## Private clean-state evidence

This integration path accepts clean saved states only. Any Journal row, including an empty tombstone, or any `journal_header` metadata row refuses integration. Complete baseline validation privately observes journal counts and header presence; endpoint deltas update those observations exactly. An unchanged hidden journal cannot be mistaken for a clean state merely because it produces no raw event. Two-way Saved/Recovered comparison remains a separate capability; integration never silently applies or drops journal data to make a candidate.

Both endpoints must match the same project, codec/projection, exact private base and immutable native key bindings. Changed envelopes, mandatory metadata, supported codec, final saved placement and record/byte totals are validated. Unknown metadata/fields and opaque Blob/Family bytes stay exact, including present-empty versus absent values and binary keys.

Private skipped-depth evidence must conservatively fit depth 256. Unknown inherited evidence with skips or an excessive conservative bound refuses preview without a hidden complete-target scan. A host may explicitly reopen a fully validated base when it chooses to obtain new evidence. Public plans and summaries cannot replace that private proof. Writer height facts, identity skips and these endpoint proofs do not establish fresh complete retained closure.

## Logical decisions and the candidate

The portable `delta_merge` planner groups Element/Type/View placement by native numeric ID; other namespaces retain exact `RecordKey` identity. It considers the complete affected logical-key union with exact base/ours/theirs alternatives. Equal concurrent additions remain conflicts because equal bytes do not establish common permanent identity. Edit/edit, edit/delete and competing placement conflicts retain complete alternatives. An unchanged record moved between placement tables is not invented as an unrelated new semantic object.

`NativeEditSession::prepare_integration(ours, theirs, preview_limits)` produces an opaque `PreparedNativeIntegration`. It exposes the versioned plan, endpoint IDs and completed work counters, but has no public constructor, Clone or deserialization. The owning session can call `prepare_integration_candidate(&preview, resolutions, transaction, message)` to derive a separately leased exact `CommitRequest` and domain-separated candidate-request commitment. The candidate is a delta relative to ours, not a materialized complete snapshot or a core tree already accepted by the writer.

Native profiles 2/3/4 and both native-rebase adapters now share one internal candidate preparation engine. Borrowed compatibility policies preserve their original choice validation, canonical commitments, logical accounting and unchanged-result behavior. The core supplies the conservative canonical request-length allowance; native placement/framing and candidate invariants remain adapter-owned. The separate complete-snapshot profile 1 and all existing public formats/defaults remain available. This does not yet implement the generic contract-based workflow owner.

Every conflict needs exactly one valid choice: `base`, `ours`, `theirs` or `delete`. Unknown/duplicate/stale choices fail. The combined selected overlay must satisfy native invariants and quotas even if each endpoint was independently valid. A choice deleting mandatory header data or a union exceeding aggregate records/bytes remains unavailable for finalization. Persistent choices can be inspected and repaired; recording a choice alone does not assert candidate validity.

An unchanged resolved result still retains explicit integration provenance through a new model revision with the same native root. Candidate construction does not write the repository. Actual publication still enforces core tree depth, shape-work and configured request limits.

## Workspace profile 2 and atomic publication

Profile 2 uses distinct canonical plan/conflict/header/decision commitments. They bind the project, exact source revision IDs and logical alternatives. They intentionally differ from profile 1's whole-snapshot commitments; a candidate-request commitment is not the old full-snapshot candidate hash. Native projection bytes, historical model objects and existing profile-1 workspace encodings remain unchanged.

Workspaces live on dedicated branches and never enter native exports. Inspection rederives the plan and audits every typed workspace transition, including exact immutable source context, recognized conflict decisions, canonical framing and retained request/root identity. A copied generic transaction receipt or public serialized plan does not prove valid workspace history.

Finalization requires `allow_unvalidated = true`, all conflicts resolved, a valid candidate, exact target head equal to ours and exact workspace head. It publishes the model result and finalized workspace status in one guarded pair transaction. Pair-wide change/byte limits and future history-room checks run before publication. Rejected or rolled-back finalization does not acknowledge either side. A failure after the separate initial workspace-branch creation can leave that branch empty; it must not reset unrelated nonempty data.

Fresh writes require the local-draft profile atomically in the core writer. Storage-health failures and profile upgrades retire private session evidence. Exact historical start/resolve/finalize retries verify their original immutable transitions and return original receipts, preserving later model/workspace heads rather than rebasing silently. Reusing a transaction with changed input fails. No writer is held while a host consumes a preview or asks a person to choose.

Profile-2 model results keep one parent. Its metadata retains base/ours/theirs and the result as provenance; selecting this profile does not create multiple-parent model revisions. The separate [DAG workflow](MERGE-DAG.md) explicitly adds workspace profile 3 and actual model parent edges after a native capability upgrade. Results remain explicitly semantically unvalidated and locally unattributed.

## CLI: explicit profile selection

The existing complete-snapshot workflow remains the default. Opt into profile 2 explicitly on every invocation:

```sh
bimv bimopen integrate --incremental start project.bimv integration/review \
  --target main --base BASE --ours OURS --theirs THEIRS \
  --expected-target-head OURS --transaction START_TX

bimv bimopen integrate --incremental inspect project.bimv integration/review --limit 100

bimv bimopen integrate --incremental resolve project.bimv integration/review \
  --expected-head WORKSPACE_HEAD --conflict CONFLICT_ID \
  --choice theirs --transaction RESOLVE_TX

bimv bimopen integrate --incremental finalize project.bimv integration/review \
  --expected-head RESOLVED_HEAD --transaction FINAL_TX --allow-unvalidated
```

Replace revision/conflict placeholders with exact 64-character content IDs and transaction placeholders with distinct 32-character transaction IDs. The global `--incremental` flag is also accepted after the integration subcommand. There is no automatic workspace-profile detection or conversion: selecting the wrong path refuses the stored framing. Native imports/exports and the existing `bimopen diff` command retain their separate complete-snapshot behavior.

`inspect --limit 0` suppresses displayed conflict/resolution lists while preserving complete counts, unresolved accounting and explicit truncation flags. It never truncates internal plan validation or makes unresolved conflicts finalizable. Final export remains a separate no-overwrite `bimopen export` command and preserves all supported native raw rows, not a semantically repaired model.

The CLI shares the native record/value/aggregate/key/file limits and `--max-ancestry`, `--max-workspace-records`, `--max-workspace-bytes`. Profile 2 additionally accepts `--max-history-bytes`, default 128 MiB, for cumulative historical typed point-read bytes. Library preview/candidate allowances below are not all exposed as CLI flags. A small display limit does not increase any work allowance. The explicit history-byte option requires `--incremental`; it is not silently ignored by the default profile.

## Independent resource scopes

Default `IntegrationPreviewLimits` values are:

| Field | Default | Scope |
|---|---:|---|
| `comparison.core` | Existing five `ChangeLimits` defaults | Shared cumulative structural reads/bytes/events/work across both endpoints; task depth is a sequential peak |
| `comparison.max_point_reads` | 100,000 | Both endpoints plus repeated/absent logical-neighborhood probes |
| `comparison.max_envelope_bytes` | 64 MiB | Cumulative accepted projected envelopes, including repeated copies |
| `comparison.max_staged_bytes` | 32 MiB | Shared cumulative logical staging across endpoint production and logical assembly |
| `comparison.max_touched_ids` | 10,000 | Shared charged touched-ID allowances across endpoint passes |
| `max_logical_keys` | 10,000 | Distinct affected logical keys |
| `max_plan_bytes` | 8 MiB | Serialized diagnostic plan JSON bytes; distinct from the binary plan-ID preimage |
| `max_candidate_changes` | 10,000 | Candidate native projection changes, also intersected with configured core caps |
| `max_candidate_bytes` | 16 MiB | Conflict-ID/choice-validation metadata, request copies and conservative canonical-encoding charges |

Internal endpoint display sampling is disabled. `IntegrationPreviewWork` contains each endpoint's `ComparisonWork` plus aggregate `point_reads`, `envelope_bytes`, `staging_bytes_charged` and `logical_keys`. Inspection exposes that work as `preview_work`, separately from `audit_steps` (endpoint ancestry plus workspace-revision visits) and `audit_bytes` (returned typed-history point-read bytes). These counters exclude full opening, exact transition replay internals and other native/health work; they cannot be added into a complete CPU or physical-I/O account. Repeated accepted reads count repeatedly; structural counters do not include every point-lookup tree traversal, health-file read or native cache effect. Errors expose no completed private token or success report.

One preview reserves its maximum staging allowance plus fixed metadata before retaining payloads; internal endpoint producers share that outer lease instead of reserving two additional maxima. A candidate reserves its own maximum bytes plus metadata. Preview, candidate, model-batch and two-way-comparison objects share the native session's count/byte ledger until dropped. Failure/cancellation releases the affected leases. These are per-session logical allowances, not global process memory, RSS, allocator-slack, CPU time or hard elapsed-time bounds.

`IncrementalIntegrationLimits` combines session/preview limits with default 100,000 ancestry/history visits per call, 100,000 workspace records, 32 MiB workspace raw bytes and 128 MiB cumulative typed history bytes. Existing repository limits are intersected rather than widened. Plan/decision history and exact transition replay remain bounded work; they are not an unbounded small-edit latency promise. Full verification and retained-history inspection have separate scopes and quotas.

## Remaining delivery

This is a local library/CLI whole-record integration path. It does not connect the native editor, provide a visible overlay or durable editor event log, infer permanent identity/dependencies, qualify geometry or semantic merging, add multi-parent/rebase semantics, authenticate resolution choices, implement missing-content transport or deliver shared review/network collaboration. Original exported native sources must remain unchanged. Platform, long-history, durability and model-capacity qualification remain separate from implementation and from any later named measurement report.

## Executed qualification

The paragraph below retains the historical profile-2 implementation/measurement checkpoint. The current integrated total and explicit DAG addition are recorded separately in [implementation status](IMPLEMENTATION.md) and [local DAG history](MERGE-DAG.md).

The implementation passes six portable classifier tests, including a 342-combination full-snapshot oracle and independent canonical vectors; eight direct producer/candidate tests; sixteen persistent/reusable-session workflow tests; eight adversarial/history-budget tests; and three CLI subprocess tests. The integrated workspace passes 774 tests with no failures and ten ordinary-runner ignores. Local strict native/portable lint and cached Windows GNU, Android ARM64 and portable WebAssembly cross-checks pass. Cross-compilation is not target-runtime qualification. See [implementation status](IMPLEMENTATION.md) for the full executed scope. The separately audited [incremental integration measurement](benchmarks/incremental-integration-2026-10-23.json) records all four sizes from 100k through 10M synthetic clean-saved native Elements against signed implementation `aed34c893d48ac6b8fa2688cc986fcea1c18601a`. It includes 101 active and 101 resolved reusable-facade inspections per size, exact retained retries and four complete selected-state oracles plus full-planner/result equivalence at every size. The [consolidated results](BENCHMARKS.md) separate repeated inspection timings from complete baseline openings, durable publication, full oracles and whole-process memory. The workload is serial, has two conflicts and a short history, and does not qualify geometry, arbitrary model capacity, editor/network collaboration or production stability.
