# Retained reference-event foundations

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

## Availability and scope

At the retained-foundation checkpoint described below, version 6 was operationally disabled and the tests covered private correspondence and transfer primitives. The later [controlled local rebase implementation](CONTROLLED-REBASE.md) activates explicit migration, public local writers and the complete event-preserving storage/transfer lifecycle. This guide documents the shared mechanics and preserves the earlier qualification scope. Existing archive families retain their original encodings.

The public read-only [workspace inspector](REBASE-WORKSPACE-INSPECTION.md) continues to inspect legacy v1 typed request correspondence through Active/Ready. Its result is public diagnostic data, not a prepared native writer certificate. The stricter private event inspector uses a separate guarded request mode and refuses legacy genesis fingerprints.

## Purpose-separated requests

The portable `rebase_guarded` module hashes a versioned outer frame containing a purpose, guard profile, project, operation, plan, optional genesis and optional workspace predecessor, followed by length-delimited exact ordinary v1 request bytes. Five purposes separate Start, Decision, Applied completion, Skipped completion and Publish completion. Start requires no genesis/predecessor/inner parent; other purposes require a genesis and an inner parent equal to the workspace predecessor. The outer hash streams its fixed context around the ordinary encoder's buffer. Native consumers must reserve encoder scratch before allocation.

The fixed Start guards derive source/observed-onto heads and three absent candidate/archive/workspace names. Occupied-empty differs from absent. Fixed Active-step guards derive source/archive original heads, mapped candidate head, exact workspace predecessor and observed onto. Pinned onto has no mutable reference predicate. These pure functions neither inspect current references nor prove ownership, historical atomic execution, native validity or user attribution. A matching purpose hash alone does not establish any of those guarantees.

## Pinned retained correspondence

Private `RebaseAudit` shares one budget and one pinned read across typed history inspections. Its checked workspace retains a lifetime-bound reference to that exact read transaction; project, snapshot and issuing-budget checks reject use with another reader or another issuing budget on the same reader. The captured request mode prevents a legacy inspection from becoming a guarded publication proof. A constructible public report cannot replace this evidence.

The full-snapshot integration constructs a private generic-closure token only after all stored generic objects, DAG edges and model transaction receipts have passed inspection. The event pass accepts that exact token/read/project. It checks canonical event key/value/project, namespace exclusion, exact guarded genesis and every decision/mapping transition, actual original deltas, Applied changed-only model results and the exact derived two-row Published completion. Completion lookup uses its recorded transaction; no event-table search reconstructs the mapping. Additional Present guards must name actual project revisions. Immutable revision forks remain valid history; current physical names or heads are not consulted and received events are never executed.

The retained pass supports all four declared base roles. That is historical correspondence, not permission to publish fresh unsigned events into signed/shared roles. Generic correspondence does not interpret opaque decisions, prove a Skipped native no-op or validate BIM dependencies, and it does not establish verified human identity.

## Shared namespace and resource accounting

Model and reference-event transaction identifiers are disjoint. Central fresh writers, early retained draft/merge lookups, signed realization paths, complete generic inspection and every reached selected revision check that exclusion before accepting a receipt. Event checks exclude model transactions and signed reverse occupants, including orphan reverse rows. A legitimate model transaction still shares its coherent signed secondary index.

`MaintenanceLimits.rebase_audit` supplies aggregate typed limits. `VerificationReport` adds event count, exact event-key/value bytes and typed audit observations; old profiles report zeros. Events share the existing transaction and byte budgets. One event pass shares all six cumulative typed work counters, conservative logical scratch/decision peaks and the original operation clock across every event. Generic closure counters remain separate. The effective typed deadline is the minimum of its allowance and the whole maintenance allowance, measured from that same start; it is not reset per event. Scratch peaks exclude allocator overhead, stacks, native caches and RSS.

Transfer wrappers deduct completed typed work before subsequent verification passes. Sequential memory reservations use peak maxima; work counters sum. Helpers that start a new inner operation shrink both remaining duration allowances once. Exhausting an unused typed deadline must not impose that deadline on legacy families without events. `BundleReport.ref_event_audit` records cumulative internal audit work; `BundleReport.verification` remains the final complete-snapshot observation. Export accounts for export and private-restore verification, staging accounts for restore verification, and catalog import deducts staged audit work before core intake verifies its two inputs.

## Archive, intake and exchange handlers

The prepared archive family is `GBBACK` followed by byte 6 and NUL, then a base-role byte 1–4. It retains existing count/row encodings, adds the event count after the old count blocks and appends ordered event rows (transaction key16, big-endian length64, canonical event). Event values are at most 10,268 bytes; framed rows are at most 10,292 bytes. Header widths for the four roles are 57/81/121/137 bytes. Existing trailer hashing remains unchanged. Export dispatch tests the event capability before DAG capability, so the new table cannot be silently omitted under an old header.

Intake uses an explicit monotonic capability matrix: plain sources may enter plain/DAG/event targets, DAG sources require DAG/event targets, and event sources require event targets. No implicit format upgrade occurs. Event union deduplicates identical keyed bytes and refuses conflicting bytes. Both cross-input event/model transaction collision directions and source catalog collisions are checked. The native event-copy boundary repeats namespace exclusion under the writer. Only separately requested local aliases/catalog changes affect references; event payloads remain retained data.

The prepared exchange family is `GBEXCH` followed by byte 3 and NUL, with header profile 3. Existing canonical JSON fields/order remain unchanged. Restored payload capability must equal header capability. Recomputed outer checksums do not make a mismatched capability acceptable. Signed-role exchange remains unsupported. A wholly self-consistent old-family bundle cannot reveal that an external party stripped newer evidence unless the receiver separately pins an expected snapshot/capability; no universal unauthenticated downgrade guarantee is claimed.

## Qualification boundary

Private generated fixtures exercise retained guarded correspondence in all four declared roles without applying reference movements. They use an isolated lower-level correspondence entry point; their original evidence did not qualify public verification, backup/restore or intake for version 6. Public lifecycle qualification belongs to the later controlled-rebase cases. Fixed old/new archive headers, bounded event rows, collision/accounting primitives and recomputed-checksum exchange refusals provide additional preparation evidence.

The later controlled local rebase checkpoint adds native Start/Applied/Skipped/publication writers, verified floor-CAS migration, public transfer/recovery cases, shared two-event quota tests, later-head retries, failure/process-exit boundaries and complete format-retirement checks. Its executed scope is recorded in the current implementation guide. General preserve-merges, intentional empty commits, signed reapplication, native semantic validity and editor integration remain separate unfinished requirements. See [implementation status](IMPLEMENTATION.md) and [open questions](OPEN-QUESTIONS.md).

## Retained-foundation checkpoint checks

The complete host workspace passes **917 tests with zero failures**, across 64 summaries; eleven top-level cases remain intentionally ignored (ten subprocess workers exercised by their parent tests and the separately authorized native-vault test, which was not repeated). The preceding inspection checkpoint had 886 cases. The 31 additions comprise five portable guarded-request cases, ten private retained-event cases, three namespace cases, one original-clock budget case, four archive cases, three intake accounting/collision cases, three exchange-budget cases and two exchange capability-framing cases. The portable core/adapter pass **199/21 cases**, with no failures or ignores. All eight local format, strict host/portable lint, portable-suite, Windows GNU strict lint, Android ARM64 and portable WebAssembly checks pass. Compilation is distinct from platform-runtime qualification. The 28-case exchange suite also passes after an equivalent range-pattern lint cleanup. No hosted CI, native-vault mutation, capacity or performance measurement was run for this foundation; historical benchmark artifacts remain unchanged.
