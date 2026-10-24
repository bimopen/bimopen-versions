# Read-only inspection of retained rebase workspaces

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

`Repository::inspect_rebase_workspace(genesis, checkpoint, audit_limits, closure_limits)` inspects an exact retained workspace interval in operational local-draft storage with merge-DAG support. It validates generic typed records and their model correspondence in one pinned native read. It neither writes a rebase result nor moves a reference.

The API currently accepts only Active or Ready checkpoints. This legacy inspector refuses Published and Cancelled transitions. The separate [controlled local rebase API](CONTROLLED-REBASE.md) provides purpose-aware native preparation and publication with explicit version-6 migration; this inspector does not grant those writer proofs or enable a rebase command.

## Inputs and returned observations

`genesis` and `checkpoint` are immutable revision IDs. The checkpoint must descend through a strictly linear workspace history from that exact parentless genesis. Physical workspace, source, candidate and archive references are not consulted: inspecting retained historical data must not require those names still to exist or still to have their original heads.

The returned `RebaseWorkspaceInspection` contains the project, both selected checkpoints, decoded plan and final state, counts of decision transitions, mappings, Applied and Skipped outcomes, a typed `work` report and a separate `selected_closure` verification report. Decision counts include replacement decisions, rather than counting only the final indexed decision rows. These are public diagnostic data, not private writer or adapter certificates.

## Typed history and exact request correspondence

The inspector checks the whole selected workspace history:

- Genesis has exactly PLAN and a derived initial Active STATE, both with absent preimages. Its parent, fixed message, transaction context, actual rows and ordinary request fingerprint must match the pure genesis template.
- The complete original selected interval is linear, ordered boundary-child through original tip, with the declared actual parent links. The excluded boundary and onto revision may have DAG ancestry.
- A decision transition changes only the indexed DECISION row. Its context binds the current workspace predecessor, exact plan/state/source step and complete original-delta commitment. Replacements require the previous exact decision BLOB preimage; unchanged decisions and hidden STATE edits are refused.
- The inspector remembers the actual parent at which each current decision was introduced. Mapping validation uses that introduction predecessor, not the later mapping checkpoint. A decision replacement updates that tracked predecessor.
- A mapping transition changes exactly the absent indexed MAPPING and the old STATE into its derived next STATE. It binds the current decision's BLOB identity and step context. The last selected mapping produces Ready; further history after a terminal state is refused.

Original-delta commitments are recomputed from the complete ordered actual tree changes, not inferred from a stored request hash or sampled records. Every workspace request fingerprint is recomputed from the exact template, including branch, transaction, expected parent, fixed message, sorted changes and their preimages. Unknown rows, extra changed rows, decision deletion, reordered steps and typed workspace merge parents are refused.

## Applied and Skipped model outcomes

For Applied, the result must be a retained linear revision with the declared project, transaction, mapped parent and request commitment. The inspector computes its actual changed record delta and reconstructs the ordinary model request using the plan's candidate branch, that exact parent and the retained result message. Its fingerprint must match the retained request commitment.

This requires **changed-only model requests**: no same-value sets, absent deletes or other predicates that do not appear in the actual tree delta. Such a request cannot be recovered from result trees alone and is refused by this correspondence contract. At least one actual model change is required for Applied. This does not change the older general draft writer's request encoding or retroactively impose the rule on unrelated history.

Skipped must preserve the mapped parent and use its declared supported outcome framing. The inspector does not execute or interpret the opaque adapter decision, so it does not prove that a native replay would have no effect. A Skipped template is not proof of the current candidate reference guard, an atomic skipped-step writer or intentional empty-commit preservation.

## Complete selected closure, once

After typed correspondence succeeds, the inspector performs one complete generic selected-closure pass over the distinct roots among:

```text
checkpoint, original tip, onto revision, final mapped tip
```

The workspace checkpoint reaches prior typed states through its revision parents. The original tip reaches the verified selected source interval. Every Applied result has the exact previous mapped tip as its parent, while Skipped preserves that tip, so the final mapped tip retains earlier Applied results. The closure pass traverses every model parent, verifies content hashes and kinds, tree structure, project and transaction-receipt correspondence under its maintenance limits.

This is selected retained closure, not an inspection of unrelated branch graphs, orphan objects, authority indexes or future event rows. It establishes generic model storage consistency, not native codec or semantic validity.

## Aggregate work and limits

One `RebaseAuditLimits` budget is shared across the complete typed audit. It is not reset for each decision, mapping or source. Defaults are:

| Allowance | Default | Scope |
|---|---:|---|
| `max_immutable_fetches` | 100,000 | Object fetch attempts, including repeated or failed reads |
| `max_immutable_bytes` | 512 MiB | Accepted encoded object bytes before copying/decoding |
| `max_workspace_revisions` | 10,000 | Workspace revision visits |
| `max_row_work` | 1,000,000 | Charged typed/revision row work |
| `max_delta_work` | 1,000,000 | Aggregate tree-comparison task work |
| `max_model_edges` | 800,000 | Directed revision-parent visits, including repeated visits |
| `max_scratch_bytes` | 64 MiB | Concurrent logical scratch reservations |
| `max_decision_bytes` | 16 MiB | Concurrent retained opaque decision payload bytes |
| `max_duration` | 30 seconds | Cooperative whole-operation wall-clock allowance |

`RebaseAuditReport` reports the six cumulative work/byte counters and the peak scratch/decision reservations. Repeated object reads are charged repeatedly. The scratch allowance includes conservative temporary comparison/template reservations; it is not a measured allocator, recursive-stack or process-RSS bound. Allocator overhead, caller inputs, native caches and operating-system I/O remain outside these logical counters. During replacement, old and new decision payloads can coexist and must fit the same retained-decision allowance. Callers may increase that aggregate allowance to accommodate simultaneous payloads; each decision remains limited to 16 MiB by the portable record profile.

`MaintenanceLimits` independently bound the final complete selected-closure pass. Typed and closure counters have separate scopes and cannot be added as a deduplicated all-history read count. Before that pass starts, its duration is reduced to the remaining audit allowance; successful completion also checks the original audit deadline. These cooperative deadlines cannot interrupt an operating-system call. The closure per-object limit also applies to the typed reader; a maximum-sized decision includes its 304-byte record frame and four-byte BLOB header and can require an explicit larger per-object allowance. No profile or caller bound is silently widened. Smaller caller limits can refuse otherwise valid data; failure returns no successful inspection report.

## What remains separate

The inspector establishes correspondence of retained generic data. It does not establish native header/journal/placement validity, geometry or dependency semantics, semantic read completeness, human identity, signed reapplication, original atomic pair provenance, reference ownership, current head predicates, fresh authorization or shared admission. Independently constructed matching outcomes do not prove which writer originally produced them.

A qualified native adapter must still validate historical native states and combined candidates. The controlled local rebase engine separately preserves complete generic mapping/decision/source closure, evaluates fresh guards and publishes its exact event/completion atomically. General preserve-merges, edited solutions, intentional empty commits and administrative recovery conflicts remain unfinished requirements. See [portable records](REBASE-DATA-CODEC.md), [exact session format guards](SESSION-FORMAT-GUARDS.md) and [implementation status](IMPLEMENTATION.md). Executed results are recorded below; native rebase and capacity qualification remain separate.

## Executed local qualification

At this inspection checkpoint, the complete workspace suite passes **886 cases with zero failures**, across 62 summaries. Eleven top-level cases remain intentionally ignored: ten subprocess workers invoked by their parent tests and the native-vault mutation test, which was not repeated. The portable core and adapter pass **194/21 cases**, with no failures or ignores. All eight local checks pass: formatting, strict workspace all-target lint, both portable suites, strict portable lint, Windows GNU all-target strict lint, Android ARM64 compilation and portable WebAssembly compilation. Target compilation is distinct from runtime qualification.

The addition includes seven independent exact request-vector tests, seven budget unit tests, seven public audit regressions and two private complete-closure regressions. The latter remove a retained model BLOB through test-only protected recording while keeping the physical floor coherent; both changed-original and identical-root original cases must fail complete selected closure without returning a report. Public cases inspect a real replacement/Applied/Skipped history after complete intake without its original physical names, reject transient unknown rows and hidden no-op predicates, distinguish selected merge refusal from an allowed excluded merge boundary, and exercise exact/one-below shared quotas with unchanged backups on failure. Increasing aggregate decision retention preserves the same valid inspection.

The independent request fixtures hand-frame six fixed known-answer requests: 640-byte genesis, 498-byte first decision, 531-byte replacement, 735-byte Applied completion, and two 688-byte Skipped/final-Ready completions. These are functional consistency results on generated repositories. No capacity, latency, process-memory, semantic/native replay, power-loss or production qualification is implied; existing benchmarks retain their named historical source versions.

The later [retained-event foundation](RETAINED-REFERENCE-EVENTS.md) shares this bounded audit engine with a stricter private purpose-aware verifier. The public legacy inspector and its scope remain unchanged, while the later controlled local rebase API activates version-6 storage separately.
