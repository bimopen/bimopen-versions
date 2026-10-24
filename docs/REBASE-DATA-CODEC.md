<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Portable typed rebase records

Status: experimental portable code foundation. `gitb_core::rebase_data` encodes bounded generic workspace records, derives their keys and commitments, and constructs an exact publication-completion request. It does not enable a native repository format, event table, replay writer, branch reset or rebase command. No native rebase runtime or capacity result is asserted here.

This module complements the [reference-event codec](REFERENCE-EVENT-CODEC.md). The existing [multiple-parent model history](MERGE-DAG.md) remains a separate implemented capability. Native model validity, exact historical closure, reference ownership, current guards, fresh transaction identity, authorization and atomic publication require additional qualified consumers. Decoded records and serialized reports are data, not validation certificates.

## Versioned framing and limits

Every record starts with its four-byte magic and an unsigned 16-bit big-endian profile `1`. All other integers are unsigned big-endian. Project, operation and transaction IDs contain 16 raw bytes; content IDs contain 32 raw bytes. Branch names use a one-byte length in `1..128` followed by the existing portable ASCII branch bytes. Unknown profiles/tags, malformed lengths, invalid names and trailing bytes are rejected.

| Record | Magic | Shape and bound |
|---|---|---|
| `RebasePlan` | `GBRP` | At most 4,096 distinct selected source IDs; decoder ceiling 256 KiB |
| `RebaseState` | `GBRS` | Active/Ready: 171 bytes; Published: 283 bytes; Cancelled: 172 bytes; decoder ceiling 16 KiB |
| `RebaseDecision` | `GBRD` | Fixed 304-byte framing/context plus at most 16 MiB opaque decision payload |
| `RebaseMapping` | `GBRM` | Applied: 315 bytes; Skipped: 268 bytes; decoder ceiling 16 KiB |
| `RebasePublication` | `GBRF` | Fixed fields plus one branch name, at most 439 bytes; decoder ceiling 16 KiB |

The plan and small-record decoder ceilings are defensive limits, not claims that every byte length below them is valid. `MAX_DECISION_BYTES` is exactly `16 MiB + 304 bytes`. Caller-supplied plan source/byte limits and decision-payload limits may be smaller; they cannot widen the profile ceilings. Empty opaque decision payloads are permitted with an explicit nonzero decision profile; understanding that payload belongs to its adapter.

Plan decoding first checks borrowed names, source count/framing, uniqueness, range commitment, role distinctness and final source identity. Only then does it allocate owned source IDs and names. Source uniqueness uses fixed 8-KiB index scratch and preserves the declared replay order. Decision decoding checks fixed context, payload framing/limit and complete input before copying the payload. Logical codec limits and reservations are not process RSS or operating-system I/O bounds. The public Serde representations support data composition/diagnostics; hostile binary intake must use the bounded canonical decoders rather than treating an unrestricted Serde allocation as bounded decoding.

## PLAN and source selection

Canonical PLAN field order is:

```text
project, operation, adapter_profile:u16, native_codec:u32, projection:u32,
replay_mode:u8=0,
source:BranchName, original_tip, boundary,
onto_mode:u8, onto_revision, onto_branch:BranchName only in observed mode,
candidate:BranchName, archive:BranchName, workspace:BranchName,
source_count:u32, ordered_sources[ContentId], selected_range_commitment
```

The only accepted replay mode is `LinearSource`. Sources are nonempty, unique, exclude the boundary and end at the declared original tip. Their order is preserved. Source, candidate, archive, workspace and an observed onto branch are distinct roles. Adapter/codec/projection identifiers must be nonzero; the generic core does not interpret them or infer that an adapter supports their values.

The range commitment is SHA-256 of the domain `gitb/rebase-range/v1` followed by NUL, project, operation, replay-mode byte `0`, boundary, unsigned 32-bit count and exact ordered source IDs. The plan identity is SHA-256 of `gitb/rebase-plan/v1` followed by NUL and the complete canonical PLAN bytes. Its onto context and reference names are therefore bound even though the range commitment alone does not include them.

These checks do not prove that the supplied sources form the actual linear interval, that every original parent exists or that their native payloads are valid. The [retained workspace inspector](REBASE-WORKSPACE-INSPECTION.md) establishes that generic interval correspondence from immutable revisions; it remains an obligation for any other codec consumer. The excluded boundary and onto revision may have DAG ancestry; `LinearSource` does not justify flattening a selected merge vertex.

## STATE, DECISION and MAPPING

STATE stores project, operation, plan identity, range commitment, next source index, mapped tip, mapping digest and phase. Supported phases are Active, Ready, Published and Cancelled. Published adds event transaction/identity and old/new source tips; Cancelled currently accepts reason code `0` only. Shape checks reject impossible indices and inconsistent Published mapped tips. `validate_for(plan)` additionally binds plan context, initial onto/digest, source-count progress and terminal original tip. It does not prove that the counted mappings exist.

A decision contains a fixed 292-byte step context, unsigned 16-bit decision profile, unsigned 32-bit payload length and opaque payload. The context binds project/operation/plan/range, source index, original and original parent, mapped parent, exact workspace predecessor, complete old-delta commitment and adapter-context commitment. Context validation can bind these fields to a plan and STATE. It does not validate native alternatives, geometry, dependencies or the opaque adapter decision.

MAPPING stores project/operation/plan, index, original, original parent, mapped parent, decision BLOB ID, old-delta commitment and one outcome:

- Applied records result revision, model transaction and exact request commitment.
- Skipped records the equivalent revision and the sole supported reason `EmptyResolvedDelta`; the equivalent revision must equal the mapped parent.

Applied rejects a result equal to its original revision or mapped parent. The retained inspector additionally checks a nonempty actual model delta and exact normalized request correspondence. Native validity and fresh prepared-step identity remain separate writer/adapter obligations. Skipped does not create a fake same-value model edit, preserve an intentional empty commit as a new commit, or discard the original path. Original empty-commit policy remains a separate unfinished contract.

`next_state(plan, state)` is a deterministic record-data transformation: it checks step order/context, advances the mapped tip/index, extends the mapping digest and changes the final step to Ready. It is not a private proof of any decision, source, result or native transition. Consumers must independently audit every referenced mapping and decision, exact original/model requests and complete actual closure.

## Record identities and original deltas

A record's `blob_id()` is the ordinary core BLOB identity: SHA-256 of `GB`, profile byte `1`, BLOB kind byte `0`, and the exact record payload. It is distinct from a bare payload SHA-256, a plan identity, workspace revision ID or reference-event identity.

The empty mapping digest is SHA-256 of `gitb/rebase-mapping-chain/v1` followed by NUL and the plan identity. Each link hashes `gitb/rebase-mapping-link/v1` followed by NUL, previous digest, unsigned 32-bit index and the mapping's core BLOB ID. This digest is an audit aid; retaining only a digest cannot replace complete mapping/decision/source history.

`original_delta_commitment` hashes:

```text
"gitb/rebase-original-delta/v1\0"
project[16], original_parent[32], original[32], count:u32,
for each strictly ordered entry:
  ElementId[16], old:Option<ContentId>, new:Option<ContentId>
```

Each optional identity uses tag `0` for absence or tag `1` plus 32 bytes for presence. A present empty-value BLOB is an actual BLOB identity and differs from absence. Duplicate/out-of-order elements and unchanged entries are rejected. The helper checks the supplied change-count budget and streams the hash without allocating a complete encoded copy. It accepts a reconstructed delta; a complete actual tree comparison and hash-verified preimages must establish that no changed entry was omitted.

Workspace keys are the first 16 SHA-256 bytes of `gitb/rebase-record-key/v1` followed by NUL and the labels `plan`, `state`, `publication`, or `mapping`/`decision` followed by unsigned 32-bit index. Indices are below 4,096. `workspace_keys(count)` returns the sorted complete key universe and rejects truncated-key collisions. The retained inspector rejects unknown rows and hidden historical changes; other consumers need equivalent checks.

## Exact publication template and unfinished native work

`publication_completion_request(plan, genesis_checkpoint, ready_state, ready_checkpoint, event)` checks a Ready context and the exact reference-event names, onto mode, source/archived tip, replacement, operation/range and checkpoint bindings. It returns a normal portable completion request with exactly two sorted changes:

1. STATE expects the Ready STATE's core BLOB identity and becomes Published with event transaction/identity and exact old/new source tips.
2. PUBLICATION expects absence and records the plan/range/genesis/Ready checkpoints, event transaction/identity, old/new tips and archived original path.

The request uses the event's declared workspace, completion transaction/message and exact Ready workspace parent. Neither record embeds its own future revision ID. Event identity therefore does not depend on the completion revision that contains that event identity. Existing v1 draft request bytes and precondition semantics remain unchanged.

The function performs no repository access and moves no source reference. Supplying checkpoint IDs is not proof that those revisions contain the claimed rows. A native consumer must verify actual typed closure and ownership, derive the exact completion, enforce reference-event versus model transaction separation, evaluate fresh current guards and atomically retain event, move the selected reference and write completion under protected storage durability. Exact retained retries must validate the original immutable context without reevaluating historical current-head predicates or rewinding later heads.

The pure `rebase_request::cancellation_request` additionally constructs one exact STATE replacement from Active/Ready to Cancelled, preserving index, mapped tip and mapping digest. The [controlled local engine](CONTROLLED-REBASE.md) binds it to a separate guarded purpose and workspace-only predicate; this pure helper evaluates no references.

The source path, old-to-new mappings, decisions and referenced revisions must survive backup, intake, cancellation and recovery. New schema/archive/intake/floor/recovery capability support and the atomic ownership start are not provided by this codec. No rebase CLI or branch-reset command follows from these pure helpers.

The full requirement still includes controlled preserve-merges replay, explicit boundary/remap and parent-collapse rules, edited resolutions, intentional empty-commit policy and signed reapplication. A linear intermediate codec does not complete that scope. Changed signed parents, preconditions, content or resolutions require a new properly authorized signature linked to preserved original events; C-02/shared admission is not established by a public record or receipt.

## Executed qualification

Nine independent vector tests pass, covering manual framing and fixed hashes, record keys, range/mapping chains, exact publication completion, absence versus empty BLOB identity, all fixture truncations, unknown/trailing input, source/payload limits and substituted contexts. Applied-original reuse is refused through validation, encoding, decoding and state advancement, while a distinct new outcome can be deterministically revalidated. This is portable record evidence, not native transaction-retry qualification.

At this record-codec checkpoint, the complete portable core suite passes 187 cases and the portable adapter 21, with no failures or ignores. The host workspace passes 863 cases with zero failures and eleven intentionally ignored top-level cases. Formatting, strict host/portable lint, Windows GNU strict lint, Android ARM64 compilation and portable WebAssembly compilation pass locally. Cross-checks do not establish target-runtime, native rebase, semantic, capacity or performance qualification. See [implementation status](IMPLEMENTATION.md) for the checkpoint scope.

The later portable `gitb_core::rebase_request` module fixes exact genesis, decision-update and mapping-completion requests. Its native [retained workspace inspector](REBASE-WORKSPACE-INSPECTION.md) verifies generic historical correspondence and complete selected closure. Those additions do not enable native replay, source-reference movement or version-6 publication.

The later [retained-event foundation](RETAINED-REFERENCE-EVENTS.md) adds guarded purpose framing and private event/completion verification and transfer handlers. The subsequent [controlled local rebase](CONTROLLED-REBASE.md) adds operational migration, generic native writers and public lifecycle tests; full native semantic replay and broader rebase modes remain unfinished.
