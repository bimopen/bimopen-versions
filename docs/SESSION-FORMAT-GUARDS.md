# Exact format guards for native sessions

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

Native edit sessions and the reusable incremental integration workflows bind their private baseline to the exact operational local format observed when the session opens. A format change requires reopening and validating that baseline again. Checking only the public local-draft role or the presence of merge-DAG support is insufficient: two different format families can share both properties.

These guards preserve existing canonical request, revision and archive bytes. They add local transaction checks, without adding authorship, authorization or shared admission.

## An opaque format expectation

`Repository::local_draft_capabilities()` returns `LocalDraftCapabilities` after reading the project and exact operational format in one healthy pinned native read. The public type has private fields and no public constructor or deserializer. It is copyable, but callers cannot replace its internal format with a public summary or a boolean.

The expectation binds the project and complete local-draft format family. It does not certify physical repository ownership, model validity, immutable object closure, identity, authority or current branch heads. Another repository handle for the same project can satisfy the same format expectation. Private native baseline evidence and prepared-operation association remain separate and continue to use their own session ownership checks.

`check_local_draft_capabilities(expected)` compares the expectation with a new observation. This is useful for retiring cached session evidence. A successful check does not lock the format against a subsequent change and cannot protect a later write by itself.

## Checks inside the operation

The following methods accept the captured expectation rather than recapturing the current format:

| API | Transaction boundary |
|---|---|
| `retained_draft_receipt_capabilities(request, expected)` | Checks the full format and project in the same pinned read as the retained lookup, before either an original receipt or a miss is returned |
| `commit_in_local_draft_capabilities(request, expected)` | Checks inside the native writer before fresh publication or an exact retained outcome |
| `create_branch_in_local_draft_capabilities(branch, from, expected)` | Checks inside the branch writer before branch creation or an existing-name refusal |
| `commit_pair_in_local_draft_capabilities(request, expected, followup)` | Checks inside the pair writer before either result or the followup callback; the existing atomic pair contract remains unchanged |
| `retained_merge_receipt_capabilities(request, expected)` | Checks in the merge receipt's pinned read before returning a retained result or a miss |
| `prepare_merge_parents_capabilities(head, additional, limits, expected)` | Checks in the pinned complete selected-parent proof read; the resulting private proof retains the exact format |

The merge writer checks that private parent proof's repository association, parent identities and exact format again inside its own writer. A format change between proof preparation and publication therefore refuses the operation. The capability check does not replace the proof's graph, model-closure or budget checks.

An exact retry still validates its original immutable request and result and does not rewind a later branch head. It must also satisfy the captured current-format expectation. Historical success is not an exemption from session retirement. The older role-only and DAG-boolean APIs retain their narrower contracts; callers that depend on an exact session format must use the complete expectation APIs.

## Session and workflow wiring

`NativeEditSession::open` captures the format before complete baseline validation and compares it again after that validation. If it changes during opening, the old baseline cannot become a session carrying a newly observed format. An open session checks health, role and the captured full format before using its cached evidence. Its commit path uses both the guarded retained lookup and guarded writer, covering a concurrent exact retention between those operations.

The modern profile-2 incremental workflow uses the same captured session expectation for workspace creation, start and resolution receipts and writes, and final model/workspace pair publication. The profile-3 DAG workflow also uses it for merge receipt lookup and parent-proof preparation before its existing atomic merge pair. These workflows do not recapture a later format to legitimize previously prepared native evidence. The historical profile-1 workflow keeps its existing contract.

These checks observe a format at defined read or writer boundaries. They do not promise continuous freshness after a method returns. Read-only summaries and cached baseline reports remain observations, not authorization certificates. Workspace start still has its documented separate branch-creation boundary: a later start failure can leave an empty workspace. This guard addition does not turn that start sequence into a new atomic ownership primitive.

## Deterministic regression coverage

The baseline-opening regression uses a private test seam immediately after format capture and before the real complete baseline walk. It performs the supported linear-to-DAG upgrade there and requires opening under the old expectation to fail. The test compares the backup and storage witness against the state after the intentional upgrade, then opens a new session successfully under the upgraded format. The seam is not a public host callback.

Additional included regressions exercise foreign-project refusal, the deliberately permitted same-project format expectation on another handle, absent and retained lookup paths, fresh and replayed writes, branch and pair guards, and exact-format mismatch despite an equal DAG boolean. Schema and recovery cases cover the legacy inventories and the staged event table's declared key encoding. Executed results are recorded below; platform-runtime qualification remains separate.

## Original staged reference-event checkpoint

The schema declares four version-6 reference-event families layered on the four DAG base roles, with the binary-keyed `ref_events` table. Capability conversion preserves that declaration across base-role changes and cannot silently downgrade it to a version-5 family.

At the original exact-guard checkpoint, the operational schema gate refused all four version-6 families. Recognizing their exact floor inventory and mechanical redo key encoding did not itself enable normal repository operation, backup or restored publication. The previous eight families retained their markers and inventories.

No version-6 upgrade or controlled rebase command was delivered by that guard-only checkpoint. The later [controlled local rebase lifecycle](CONTROLLED-REBASE.md) adds explicit migration, event/workspace verification, guarded generic native publication, transfer preservation and recovery qualification. The same full-format comparison retires prepared local tokens when the capability or base role changes. The portable [reference-event codec](REFERENCE-EVENT-CODEC.md) also remains input framing rather than a native publication proof. See [native sessions](INCREMENTAL-NATIVE-SESSIONS.md), [merge DAGs](MERGE-DAG.md) and the [open requirements](OPEN-QUESTIONS.md) for the broader scope.

## Executed qualification

At the guard-only checkpoint, the complete host-workspace suite passes 863 cases with zero failures; eleven top-level cases remain intentionally ignored as described in [implementation status](IMPLEMENTATION.md). The five exact-format core regressions pass again after test-only lint cleanup. The real baseline-opening upgrade and coherent protected future-format quarantine regressions also pass in the complete suite. All eight local format/lint/portable/target checks pass. Cross-compilation establishes no target-runtime or future-format availability claim; no performance result is asserted for these guards.
