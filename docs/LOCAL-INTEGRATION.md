<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Experimental local record integration

This common BIM practice has it the default whole-snapshot profile 1. The separate [edited-resolution workflow](EDITED-RESOLUTIONS.md) adds opt-in profile 4 with owned replacement values and recognized-reference consequences; existing profiles retain their encodings.

The BIMopen adapter provides a conservative, exact-record three-way planner and persistent integration drafts. A draft retains an explicit common base, both input revisions, the plan commitment and individual conflict decisions. The target model remains unchanged until successful finalization.

This is an experimental local, unattributed workflow. It does not establish permanent object identity, model-reference validity, geometric compatibility, shared admission or approval. Finalization requires an explicit opt-in to an unvalidated local result. The [native adapter](BIMOPEN-ADAPTER.md), [local delivery plan](LOCAL-FIRST-DELIVERY.md) and [open contracts](OPEN-QUESTIONS.md) describe the remaining scope.

## Inputs and plan

`merge::plan_three_way(base, ours, theirs, limits)` accepts three structurally valid native version-2 snapshots. Every input must represent clean saved state: any journal row or `journal_header` causes refusal. The planner never clears a working journal or guesses a recovered-state materialization.

Persistent `workflow::start_integration` additionally requires immutable BIMopen Versions source revision IDs in the same local-draft repository. The declared base must be an ancestor of both input revisions within the ancestry budget. The target head must equal the explicitly supplied `ours` revision when beginning a new draft. The caller remains responsible for establishing that the native copies belong to one document lineage.

An element is one logical planning unit across the native element/type/view placement tables. Other data remains grouped by its exact native namespace/key, including document-wide header and opaque resources. The initial rules are:

| Three-way case | Record-level outcome |
|---|---|
| Only one side differs from the base | Select that complete alternative |
| Both sides make the same change to an established record | Select the shared alternative |
| Both sides add a record absent from the base | Explicit concurrent-add conflict, even for equal bytes |
| Both sides change an established record differently | Explicit edit/edit or placement conflict |
| One side deletes and the other edits | Explicit edit/delete conflict |

Whole envelopes are selected; there is no property/geometric merge. Equal numeric IDs do not prove shared creation identity, and different IDs do not prove independent effects. Native IDs can be reused, levels/types/settings couple objects, and geometry can create relationships without stored reference IDs. No dependency, constraint or clash validator is implemented by this planner. `semantically_validated` remains `false` for every plan and result, including plans without record conflicts.

The planner detects concurrent additions absent from the base, but cannot detect delete/recreate or undo-based incarnation reuse hidden behind an ID already present in the base. Such cases can appear as ordinary modifications or equal changes. A common base and matching native ID/kind do not prove object-incarnation continuity; the unvalidated-result opt-in does not supply that missing provenance.

Plan and conflict IDs bind the exact ordered input context. They are SHA-256 summary commitments, not BIMopen Versions revision addresses, signatures or admission receipts. Conflict summaries contain keys, placement and content hashes rather than raw payloads. The original source snapshots remain unchanged. Resolution IDs from a different plan cannot be silently reused.

## Persistent draft and decisions

A workspace is a dedicated local branch containing typed workflow metadata and decision records. It is separate from native model branches: workflow rows are never inserted into a native file's metadata or exported as native model data. Starting a draft does not modify its target.

The stored context identifies the project, workspace, target, base/ours/theirs revisions and plan. Inspection reloads the referenced source snapshots and rederives the plan instead of trusting a serialized plan or candidate. Typed inspection checks the workspace context and transition history. Unknown rows, altered context, incompatible decisions and missing source closure are refused.

`resolve_integration` records one conflict choice against an exact workspace head. Supported choices select the complete base, ours or theirs alternative, or delete the planning unit. Profiles 1–3 retain those choices; the separate opt-in profile 4 accepts bounded edited whole-record values. A later decision can replace an earlier choice; the previous workspace revision and its decision remain retained. Decisions are local draft history, with no verified resolver identity or signature claim.

Inspection reports unresolved conflicts separately from raw candidate availability. A complete decision set can still produce an invalid candidate, such as deletion of the required native header or a result exceeding its byte quota. Such a decision remains inspectable and editable: `candidate_available` is false and `candidate_error` explains the failure. A subsequent valid choice can repair the draft. Candidate availability does not prove semantic validity or that the target/workspace heads are still publishable.

## Finalization and retained provenance

`finalize_integration` requires:

- The original active workspace head and an explicit transaction ID.
- A complete decision set producing a structurally valid, bounded native candidate.
- The target still at the recorded `ours` revision and the workspace still at its expected head.
- `allow_unvalidated = true`; the CLI equivalent is `--allow-unvalidated`.

The opt-in acknowledges the absence of model/geometry validation. It is not an approval, delivery, authenticated resolution or evidence of correct BIM coordination. Callers needing those properties must retain the draft until a qualified validator or review procedure exists.

The target-model commit and workspace completion commit are published in one native writer transaction through `Repository::commit_pair`. The completion record binds the actual result revision, candidate commitment, resolved workspace revision, transaction context and message. Failure of either request aborts both fresh updates. A stale workspace cannot publish an otherwise valid target request, and an advanced target cannot silently receive the old plan. Replanning requires a new workspace; this is not automatic rebase.

In this profile, both histories use the existing single-parent revision format. The model result is a child of `ours`; workspace completion is a child of the resolved draft. Base and alternate source paths are retained through explicit typed references and the repository's retained objects. This profile does not itself create multiple-parent model history. The separate [DAG workflow](MERGE-DAG.md) selects new workspace profile 3 and actual model parent edges; old profile-1 history is not rewritten. Even a candidate identical to the selected input receives an explicit integration revision, preserving its recorded result context.

## Retry and interrupted work

Start, resolve and finalize requests require caller-established transaction IDs. Retain their original inputs and expected heads before submission. Exact retries retrieve the original successful receipts after later head changes; changed requests cannot reuse the same transaction identity. Finalization retries preserve the original target and workspace results without applying the candidate again.

`commit_pair` rejects a mix of one historical receipt and one fresh request. Two matching retained receipts are accepted as a replay, but the generic helper alone is not independent proof that they originally committed together. Workflow inspection separately validates its retained completion context and candidate links.

Starting a workspace creates its empty branch before committing typed state. A failure in that interval can leave an empty branch. No start receipt is returned before typed state commits, and an exact retry may reuse the empty branch. An existing nonempty branch is not reset. Finalization uses the atomic two-commit helper rather than this initial branch-creation sequence.

A storage error can have an uncertain outcome. Keep the exact retry identity and inspect/retry; do not infer that a failed response proves no durable work exists. These mechanisms do not close the separately documented model/history corruption and recovery qualification gap, or qualify physical power loss.

## CLI sequence

The repository must already contain the three native input revisions. Replace uppercase placeholders with their full revision/conflict identifiers. Example public transaction IDs below are distinct; use fresh identities for separate real operations.

```sh
bimv bimopen integrate start project.bimv integration/review --target main --base BASE_REVISION --ours OURS_REVISION --theirs THEIRS_REVISION --expected-target-head OURS_REVISION --transaction 101112131415161718191a1b1c1d1e1f
bimv bimopen integrate inspect project.bimv integration/review --limit 100
bimv bimopen integrate resolve project.bimv integration/review --expected-head WORKSPACE_REVISION --conflict CONFLICT_ID --choice theirs --transaction 202122232425262728292a2b2c2d2e2f
```

Repeat resolution and inspection as needed, using the returned workspace revision each time. Resolution choices are `ours`, `theirs`, `base` and `delete`. The inspection sample limit bounds the displayed conflict and resolution lists; it does not reduce the full validation work.

Only after reviewing the explicit unvalidated-result boundary:

```sh
bimv bimopen integrate finalize project.bimv integration/review --expected-head RESOLVED_WORKSPACE_REVISION --transaction 303132333435363738393a3b3c3d3e3f --allow-unvalidated --message "Reviewed local record selections"
bimv bimopen integrate inspect project.bimv integration/review
bimv bimopen export project.bimv RESULT_REVISION integrated-copy.bimopen
```

Native export writes a new file with all retained model rows. It does not insert workflow metadata into that file or make a semantic validation claim. No network, voter cluster or credential store is required for this local-draft subset.

## Limits, backup and qualification

`IntegrationLimits` contains the [adapter limits](BIMOPEN-ADAPTER.md#export-limits-and-failure-handling), an ancestry budget of 100,000 revisions, up to 100,000 workspace records, and 32 MiB of workspace value bytes by default. Stored state and individual decisions also have fixed encoding bounds. CLI overrides are `--max-ancestry`, `--max-workspace-records` and `--max-workspace-bytes`, alongside the native limits. Explicit limit failures do not discard input revisions or choose a partial merge.

The initial implementation reloads full source snapshots, scans bounded ancestry and validates retained workflow transitions. It is not an incremental editor feed, and these limits are not process RSS or latency guarantees. No production-scale merge, ten-million-object native integration, long conflict history, multiuser or geometric qualification is implied by earlier opaque-store measurements.

Complete core backups retain the stored workflow/model objects, decisions and source history. Generic core verification checks its native object graph; references embedded in typed workflow bytes require `inspect_integration` after restoration. A generic backup verification result alone does not establish that a workspace's typed source closure is complete or its decisions are coherent.

Adversarial qualification covers stale target/workspace heads, changed retry context, metadata/decision corruption, missing typed closure, invalid candidate repair, resource bounds and independent source-deleted backup restoration. See [implementation status](IMPLEMENTATION.md) for exact executed evidence. Persistent conflicts in this local record subset do not close identity mapping, semantic merge, collaborative undo, signed resolution provenance, shared admission or the full daily-workflow contracts.
