# Controlled local draft rebase

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

## Scope

The Rust library and CLI support guarded local rebase of an explicitly selected **linear source interval** of opaque record revisions. It preserves the original history, records each decision/mapping, advances a separate candidate and publishes an exact reference event. Complete native BIM semantics, verified author identity and shared admission remain separate requirements. A stored opaque choice is not a native validity certificate.

This is an intermediate implementation of the broader controlled-rebase requirement. [Clean native-record replay](NATIVE-REBASE.md) adds retained whole-record choices and genuine empty-result skips. Selected merge revisions, preserve-merges replay, intentional empty commits, signed reapplication, qualified native semantics and editor integration remain unfinished. Cancellation closes Active/Ready workspaces without removing their history. A merge at the excluded boundary is permitted. The source interval contains at most 4,096 distinct revisions. The [specification](SPECIFICATION.md), [open questions](OPEN-QUESTIONS.md) and [implementation status](IMPLEMENTATION.md) retain the full scope.

## Explicit capability

`Repository::upgrade_ref_events(limits)` requires an already explicit merge-DAG capability. It verifies the complete previous snapshot, captures its exact profile/project/protected floor, then compares those preimages in one durable writer before creating the empty event table and changing the format marker. A concurrent write refuses the stale migration. Existing model objects, transactions and branch heads are preserved. A healthy supported-capability retry is a no-op; it does not claim a repeated full scan.

All four base roles can retain, verify, archive, restore and recover event history. Their exact table inventories are 5/8/13/15. Ordinary role upgrades preserve the event capability. Fresh unsigned rebase writers require the local-draft event role. Prepared local tokens are retired by any complete format change, including a later base-role upgrade; all-role historical inspection does not weaken that fresh-writer rule.

The CLI exposes explicit storage capability selection and maintenance quotas:

```sh
gitb storage enable-merge-dag project.gitb
gitb storage enable-ref-events project.gitb
gitb storage status project.gitb
```

Both upgrades verify before mutation. The generic scripting commands below expose the implemented LinearSource lifecycle; a qualified native editor replay flow remains unfinished. Native format version 6 and exchange envelope profile 3 are distinct capability numbers.

## Workflow and private preparation

```text
source: original tip -------- retained unchanged until final publication
                |
                +---- archive: original tip (preserved)
onto revision --+---- candidate: mapped tip -- Applied model -- ...
                |
                +---- workspace: PLAN + Active STATE
                              -> DECISION (and replacements)
                              -> MAPPING + next STATE
                              -> Ready
                              -> Published STATE + PUBLICATION
                                   + retained event + source move
                              -> Cancelled (from Active or Ready; STATE only)
```

| Library operation | Effect and required evidence |
| --- | --- |
| `prepare_rebase_start(plan, limits)` | Pinned generic source/onto closure, exact linear links and excluded boundary/project/receipt checks. Returns same-handle, exact-format private preparation. |
| `start_rebase(prepared, transaction)` | In one writer, check source/observed-onto and three absent names, create candidate/archive/workspace, retain the exact guarded genesis. Occupied-empty is not absent. |
| `prepare_rebase_workspace(genesis, checkpoint, limits)` | Strict purpose-aware typed history through Active/Ready/Cancelled, actual original delta/current decision when Active, and complete selected generic model closure. Returns privately captured plan/state/context. |
| `record_rebase_decision(prepared, decision, transaction)` | Retain or replace only the current indexed decision under fixed source/archive/candidate/workspace/onto predicates. Context binds the actual original delta and exact workspace predecessor. |
| `apply_rebase_step(prepared, model_request, completion_transaction)` | Atomically retain a normalized changed-only candidate request and its exact guarded mapping/state completion. Both requests share change/value/shape/work limits; transactions must differ. |
| `skip_rebase_step(prepared, completion_transaction)` | Record an explicit generic Skipped declaration and mapping/state, preserving the mapped model tip. The core does not infer that native replay is empty; a native adapter must establish that independently. |
| `cancel_rebase(prepared_active_or_ready, transaction)` | Append exact terminal Cancelled STATE under the workspace predecessor guard. Other reference heads are preserved, including independently advanced heads. |
| `publish_rebase(prepared_ready, request)` | Verify immutable required/additional Present guard closure, then atomically retain the event and exact Published completion and move the source to the mapped revision. |

The prepared values cannot be constructed or deserialized by a public caller. Their getters provide diagnostic data and derived opaque step context. They are not author credentials, ownership leases or native model validity proofs. Read preparation establishes immutable generic facts; the final writer repeats the full format/project association and fresh reference predicates.

An Applied request must use the candidate branch and mapped parent and contain only actual changes. Same-value sets and absent deletes refuse, as does an empty request. The ordinary canonical model request fingerprint is retained; mapping completion has its separate guarded Applied purpose. The model and workspace form one protected transaction, with both outcomes fresh or both retained. A failure never acknowledges a partially published pair.

The fixed fresh-step guards preserve the original source/archive tips, mapped candidate and exact workspace predecessor, plus the observed onto head when selected. Pinned onto has no mutable reference predicate. A stale guard requires explicit caller reconciliation; the engine does not silently replace the captured context.

## CLI scripting

After explicit capability selection, the CLI exposes the generic engine:

```sh
gitb rebase start project.gitb --plan-json plan.json --transaction TX
gitb rebase status project.gitb --genesis G --checkpoint W --adapter-context CONTEXT
gitb rebase decision project.gitb --genesis G --checkpoint W --decision decision.bin --transaction TX
gitb rebase apply project.gitb --genesis G --checkpoint W --request-json changes.json --completion-transaction TX
gitb rebase skip project.gitb --genesis G --checkpoint W --completion-transaction TX
gitb rebase publish project.gitb --genesis G --checkpoint W --request publication.bin
gitb rebase cancel project.gitb --genesis G --checkpoint W --transaction TX
```

`G`, `W` and `CONTEXT` stand for exact 64-digit hexadecimal content IDs; `TX` stands for an explicit 32-digit hexadecimal transaction ID. Each operation has its own transaction identity. Preserve its exact inputs and **pre-operation** checkpoint for retries. The CLI never substitutes the latest workspace head or upgrades a repository implicitly. All commands accept the maintenance flags above/below. Standard output is the existing JSON result envelope; failures use the existing JSON error channel. Argument-parser failures report `invalid_arguments` and exit status 2.

`plan.json` is the strict Serde representation of `RebasePlan`; `changes.json` is the strict `CommitRequest` representation. The plan must include the actual source interval, boundary, onto context and matching `selected_range_commitment`, derived with `rebase_data::range_commitment`; the CLI does not discover an interval from branch names. Byte arrays in model JSON represent exact opaque record values. Plan/model transport limits are 1 MiB/96 MiB; canonical core change, value and profile ceilings remain authoritative. JSON rejects unknown fields and trailing values.

`decision.bin` contains `RebaseDecision::canonical_bytes()` (GBRD), with its context derived from the Active status response and an explicit adapter commitment. `publication.bin` contains `RefUpdateRequest::canonical_bytes()` (GBRU), with exact Ready/genesis checkpoints and sorted read guards. The bounded binary decoders reject trailing bytes and unsupported framing. These are library-generated generic scripting artifacts. For clean native-record replay and whole-record choices, use the separate [native facade and CLI](NATIVE-REBASE.md); interactive editor conflict editing remains unfinished.

Inputs must be regular, non-symlink files. Known special files are refused before opening; the opened file's type/size and exact end are checked again before repository access. Size caps precede input-buffer allocation. This is bounded local input handling, not an immutable filesystem snapshot or protection against a malicious concurrent path replacement. No input bytes are echoed in parser errors.

`status` privately verifies an exact Active/Ready/Cancelled checkpoint and prints a payload-free summary. An Active status can derive `step_context` when `--adapter-context` is provided; Ready/Cancelled return no active step context. Status currently does not inspect a Published checkpoint through this entry point. Prepared-history scans and complete generic closure remain required on each separate CLI invocation, so this interface makes no large-model latency claim.

## Cancellation without restoring other heads

`cancellation_request` changes exactly STATE from its actual predecessor BLOB to the same context, index, mapped tip and mapping digest with `Cancelled { reason: 0 }`. Its fixed message and separate guarded purpose `CancelCompletion = 6` preserve all earlier request bytes. It can follow Active with or without a decision, or Ready after the final mapping. The strict guarded auditor accepts this exact transition and rejects any later workspace transition. Legacy correspondence inspection does not reinterpret it.

Fresh cancellation checks only the exact workspace predecessor in the same protected writer. Source, candidate, archive and observed-onto references may have advanced independently; none is moved, restored or deleted. Original revisions, decisions and mapped results remain retained even when their current physical names change. A stale workspace refuses; callers must inspect and reconcile the newer checkpoint. Exact retries use the old predecessor, validate the retained cancellation outcome and preserve any later head. This records abandonment; it does not release a lease or establish user authority. Once Published, cancellation cannot undo publication: a correction requires a new controlled operation.

## Publication and immutable retries

Publication binds the exact genesis, Ready checkpoint, source old/new tips, original archive, candidate, onto, completion transaction/message and sorted additional reference predicates. Absence, occupied-empty and present revision are distinct. Present additional guards must have complete actual project revision closure. The source and read guards are evaluated before any fresh publication effects, inside the same writer. Candidate/archive/onto references stay unchanged; the workspace advances to the exact two-row completion and the source advances to the retained mapped revision.

An event transaction shares no identifier with a model transaction or signed reverse occupant. The completion has a distinct model transaction. Fresh and retained ordinary, merge, pair, signed, selected-closure and intake paths enforce namespace separation. A coherent model/signed-secondary link remains valid. Incoming events retain immutable evidence and **never execute local reference movements**.

Exact historical retries do not require old physical heads or reset later heads. Small workspace transitions are independently predicted from their immutable predecessor; the native retained revision, live generated structures and replacement values must match. Prediction retains only generated nodes and hashes borrowed payloads, avoiding a second payload-sized model shadow.

A retained Applied pair additionally requires a pinned strict audit of its actual completed workspace and complete selected model closure before acquiring the writer. That read shares the writer's original budget and clock. The writer then compares the exact proven model/completion identities. A receipt racing a preflight miss returns `HeadChanged` for retry, rather than accepting an unproved result. A matching fingerprint with a coherent wrong result tree or a missing untouched value is insufficient.

`RebasePublicationReceipt.work` reports the shared typed writer observations. `guard_closure` separately reports complete required/additional Present guard closure work. Neither report is an input proof or a verified authorship claim.

## Resource and durability boundaries

One guarded call shares the typed work counters across its helpers, optional retained audit and actual native model writes. Reservations precede owned template, encoder, predictor and bulk-build allocations. The empty-root bulk path reserves a conservative 512 logical bytes per changed row plus fixed metadata and the largest raw value buffer. Old retained decision payloads are accounted separately. Native caches, allocator overhead, stacks, blocked I/O and process RSS are outside these logical reservations. Storage logging/recovery has its own retained-byte and integrity limits.

Local opt-in [CPU execution](PARALLEL-EXECUTION.md) can hash independent Applied replacement values concurrently. Its batch metadata consumes the same writer scratch allowance; rebase history/closure inspection remains serial.

Default typed limits are 100,000 immutable fetch attempts, 512 MiB accepted encoded bytes, 10,000 workspace visits, one million row work, one million delta work, 800,000 visited revision-parent edges, 64 MiB logical scratch, 16 MiB concurrently retained decisions and 30 seconds. Complete generic inspection has separate maintenance counters. Its time still consumes the same whole operation allowance; raising only a generic timeout does not raise the typed timeout. Limits may require explicit adjustment for large or long-history repositories.

CLI maintenance, exchange and recovery share `--max-rebase-immutable-fetches`, `--max-rebase-immutable-bytes`, `--max-rebase-workspace-revisions`, `--max-rebase-row-work`, `--max-rebase-delta-work`, `--max-rebase-model-edges`, `--max-rebase-scratch-bytes`, `--max-rebase-decision-bytes` and `--max-rebase-seconds`. Their defaults match the library. `--max-seconds` bounds the whole maintenance operation; `--max-rebase-seconds` supplies the typed allowance measured from that same start. The effective deadline is their minimum. All remain explicit quotas, not capacity or latency guarantees.

Increasing aggregate decision retention does not widen the 16 MiB per-record decision ceiling. A maximal decision also includes its 304-byte frame and four-byte BLOB header; ordinary value and maintenance object quotas must allow those bytes. Concurrent prepared/inspected decisions can require a larger aggregate allowance. Bounds are cooperative and cannot interrupt blocking operating-system calls.

All final fallible quota/report checks precede commit. Fresh acknowledgments follow the protected Completed boundary. Failure or process exit before acknowledgment requires health inspection and, where indicated, explicit recovery to a new replica. Prepared recovery reconstructs exact prior/proposed images and does not repair the source implicitly. Recovery preserves event, model/reference effects and completion together.

## Replication and qualification scope

The v6 archive retains all old encodings and appends ordered canonical events under the exact role-tagged header. Event-aware intake is monotonic and checks cross-replica transaction collisions in both directions. Exchange profile 3 requires exact header/payload capability parity. Export/staging/import consume cumulative typed work across internal verification passes and never reset a typed deadline per event. Old families do not acquire an unused typed timeout. See [retained event mechanics](RETAINED-REFERENCE-EVENTS.md) and [offline exchange](OFFLINE-EXCHANGE.md).

Generated regression models exercise real public writers, four-role history retention, source-deleted restoration, completed and Prepared recovery, two distinct events sharing one audit budget, mixed receipts, namespace collisions and later-head retries. These tests do not establish production/native semantic validity, network consensus, geometry capacity, large-model rebase latency or runtime qualification on other operating systems. Historical large-record benchmarks keep their original source provenance; no performance improvement is inferred from this addition.

## Controlled-engine checkpoint qualification

The complete host workspace passes **965 tests with zero failures**, across 69 summaries. Twelve top-level cases are intentionally ignored: eleven subprocess workers invoked by their parent fault tests and the native-vault test, which was not repeated. This adds 48 executing cases to the preceding 917-test foundation: thirteen private writer/budget/recovery cases, twenty-eight public native workflow/lifecycle/namespace/publication cases, two positive event-exchange cases and five CLI argument/command cases. Executed scenarios include a 4,000-row empty-parent build with same-transaction retry after scratch refusal, all four base roles, eight exact prior/proposed migration images, two distinct events sharing all resource allowances, source-deleted restoration, both cross-replica namespace directions and immutable later-head retries. Private cases reject a floor-coherent forged Applied tree and a missing untouched value; publication process exits exercise Prepared, native-committed and Completed boundaries. The portable core/adapter suites pass **199/21 cases**, with no failures or ignores. All eight local format, strict host/portable lint, portable-suite, Windows GNU strict lint, Android ARM64 and portable WebAssembly checks pass. The six public native-step cases also pass after an equivalent conditional lint cleanup; the 30-case exchange suite passes. Target compilation is separate from runtime qualification. No hosted CI, new credential-store mutation, large-model rebase benchmark or performance measurement was run; historical benchmark artifacts remain unchanged.

## CLI and cancellation checkpoint qualification

The complete host workspace passes **980 tests with zero failures**, across 72 summaries. Twelve top-level cases remain intentionally ignored: eleven subprocess workers exercised by their parent fault tests and the separately authorized native-vault mutation test, which was not repeated. The 15 additions over the 965-test controlled-engine checkpoint are six native cancellation tests, four independent portable cancellation vector/boundary tests and five real subprocess CLI workflows. Cases cover Active/Ready cancellation with independently advanced model references, exact later-head retries, stale workspace and writer-value rollback, ordinary-purpose impersonation refusal, source-deleted restoration, a complete two-source Applied/Skipped publication and all four malformed/trailing/oversized input families before repository opening. The portable core/adapter suites pass **203/21 cases**, with no failures or ignores. All eight local format, strict host/portable lint, portable-suite, Windows GNU strict lint, Android ARM64 and portable WebAssembly checks pass. Target compilation is separate from runtime qualification. No hosted CI, credential-store mutation, new benchmark or performance measurement was run; historical benchmark files remain unchanged.
