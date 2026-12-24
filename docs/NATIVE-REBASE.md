# Clean native-record rebase

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

This common BIM practice has it native adapter profile 1, which remains the CLI default. The separate [edited-resolution guide](EDITED-RESOLUTIONS.md) documents explicit adapter profile 2, owned replacement bytes, `GBNR` decision profile 2 and recognized-reference impact commands. Existing profile-1 bytes and interpretation remain unchanged.

The experimental Rust facade and CLI connect the [guarded linear rebase engine](CONTROLLED-REBASE.md) to BIMopen's version-2 native-record projection. Each step replays a selected original change onto the current candidate, retaining whole-record conflicts and explicit choices. The original history remains available. Results require explicit acceptance of **structural checks without qualified model validation**.

This supports local unsigned drafts. It does not establish geometry or reference correctness, permanent object identity, verified human authorship, shared admission, or live editor integration. Future native codecs require explicit qualification; an unsupported format/version fails rather than changing old history.

## Exact step and retained choices

For each source revision, the private native preview uses:

```text
base   = original parent
ours   = current mapped candidate
theirs = original source revision

original parent -- original source ---- next original
       \                 |
        \ onto -- mapped result ------- next mapped result
                    |
workspace: retained choices -> Applied mapping + next state
                           -> Skipped mapping + next state
```

The second and later original parents need not be ancestors of the mapped candidate. This flow uses direct endpoint comparisons, rather than the ordinary integration workflow's common-ancestor requirement.

`NativeRebaseSession::open(repository, genesis, checkpoint, limits)` opens an already started guarded Active operation. Its plan must advertise adapter profile 1, native codec 2, projection 1 and `LinearSource`. Opening fully validates the exact original-parent native baseline. `prepare_step(checkpoint)` derives both complete endpoint deltas and an opaque `PreparedNativeRebaseStep`; public plan/context/work reports are diagnostic data, not importable validation evidence.

`record_decision(&step, choices, transaction)` persists a replacement set of known conflict choices: Base, Ours, Theirs or Delete. Partial sets, including an empty list, can be saved. Duplicate or foreign conflict IDs refuse. Completion separately requires every conflict to resolve and the resulting records to pass structural checks. Selecting Delete for mandatory metadata therefore cannot publish an invalid result. An empty list also records an automatic, conflict-free step.

`retained_choices(&step)` returns the recorded subset after verifying its native context, recomputing its plan and checking all conflict IDs. The returned value holds a pending-budget lease. CLI inspection returns sampled choices and an exact unresolved count, allowing a replacement without losing earlier decisions.

The canonical decision payload starts with `GBNR`, decision profile 1, native codec 2, projection 1, classifier 2, native plan CID and choice count. A 52-byte header is followed by strictly sorted 33-byte conflict-CID/choice rows. The hard ceiling is 65,536 choices and 2,162,740 payload bytes. Defaults allow 10,000 choices and 1 MiB. Decoding checks framing, count, ordering, tags and exact EOF before allocating choices. The adapter hash binds the guarded genesis, every core step-context field except the hash itself, and the length-framed canonical payload.

The retained decision's introduction predecessor differs from its later workspace checkpoint. Core history verification establishes the actual introduction; the adapter preserves it when rechecking the hash. It never substitutes the current checkpoint or treats an arbitrary generic opaque decision as native validation.

## Completion, empty results and retry

`complete_step(checkpoint, model_transaction, completion_transaction, message, allow_unvalidated)` reconstructs the clean preview, retained choices and actual changed-only request. It requires `allow_unvalidated = true`. For a nonempty result, the guarded core writer atomically publishes the candidate model and mapping/workspace completion. All fixed reference, exact format, project, transaction and quota predicates remain enforced. It never publishes the model separately before recording the mapping.

Both native adapters now share the incremental integration candidate engine, including its private owner/base checks, lifetime ledger, changed-row construction and pre-publication observer boundary. Compatibility policies retain their original decision/choice domains and accounting; this unifies candidate preparation without changing either replay codec or merging the two meaningful source/mapped cursors. The generic workflow/replay driver remains separate unfinished work.

An unchanged resolved model produces a real `Skipped` mapping. No unchanged manifest edit or synthetic model revision is created. Only the completion transaction and retained decision identify that Skip; the unused model transaction/message do not acquire a stored model-request identity. Existing ordinary integration profiles keep their previous no-op integration behavior and canonical bytes.

After acknowledged completion, a prechecked private handoff advances the reusable baseline to the validated original endpoint. It copies retained evidence without fallible reads after acknowledgement and does not pretend the candidate head equals the original source. A failed writer leaves the cursor unchanged. An uncertain outcome retires the affected native session and requires existing verified reopening/recovery.

Keep the exact pre-operation checkpoint, transaction identities and all meaningful request arguments for retries. A retained old completion rederives its exact historical base and plan and delegates to the core's immutable receipt/transition proof. Historical baselines are fully scanned and share the outstanding-operation ledger; retries do not rewind newer cached cursors or live references. An externally advanced step beyond this facade's cursor requires reopening. Opening an Active historical checkpoint remains possible when the live workspace has subsequently completed or been cancelled.

## Indexed mapped-candidate sessions

The opt-in Rust `rebase::IndexedNativeRebaseSession` and `rebase_edited::IndexedNativeRebaseSession` retain a diagnostic recognized-reference index alongside their existing profile-1/profile-2 replay engines. Open with `(repository, genesis, checkpoint, NativeRebaseLimits, IndexLimits)`. Existing unindexed APIs, CLI behavior, canonical decisions and core requests keep their formats.

`source_baseline()` identifies the original parent/source cursor. `candidate_revision()` and `candidate_index()` identify the separate mapped result. Opening completely validates both exact endpoints and builds only the mapped parent's index; it does not retain a second original-source index. Native and reference adapter limits are intersected before either endpoint opens. Index reads check the original owner's storage health and captured complete capability. They describe an acknowledged immutable revision, without continuous selected-head freshness.

Completion first reconstructs and validates the actual resolved candidate. A private observer passes every changed raw key and replacement to index preparation, including deletion of an old placement key and insertion of its new E/T/V key. It does not infer deletion keys from projected hashes or use conflict samples as a complete delta. Edited raw bytes remain borrowed from the validated retained choices during staging. The complete candidate overlay is indexed before atomic model/workspace publication; the derived index is diagnostic and never authorizes that publication.

All index metadata and staging allowances are reserved against the source session's existing pending ledger. Endpoint producers finish before this additional reservation; the owning preview, candidate, core and choice leases remain charged through completion. A held prepared step or choices can still exhaust the configured allowance: drop unnecessary retained work, select smaller explicit operation allowances, or explicitly configure a sufficient budget. No default ceiling is silently widened. A parser, index, pending, native or core refusal leaves the cached source cursor, mapped index and persistent model unchanged. An uncertain writer outcome retires native access and requires verified reopening.

After an Applied acknowledgment, already staged roots are installed with the exact acknowledged model revision. A genuine Skip advances only the original-source cursor; the candidate revision and index remain unchanged. No fallible index parsing, allocation or storage access follows acknowledgment. A first exact retained completion recognized by an owner reopened at its predecessor advances that owner's logical source and candidate together. An older retry after later local steps reconstructs its own historical native evidence but never stages or installs an old patch against the newer live candidate index. This distinction follows the logical step index, rather than the receipt's `replayed` flag alone.

The index covers the existing incomplete recognized-reference profile. It does not establish qualified semantics, complete dependencies, stable object incarnation, signed reapplication, editor integration or large-model rebase performance. Generic cancellation/publication remain independent guarded operations; a cached index is not evidence that they are permitted.

The indexed-rebase addition passes all 16 new native regressions within a 1,173-test complete host workspace and nine local checks on unchanged source. Portable suites and cross-compilation are recorded in [implementation status](IMPLEMENTATION.md#indexed-mapped-candidate-rebase). These tests qualify guarded record/index behavior, not large-model replay latency or physical durability.

## CLI

Start with the existing `rebase start` and a strict `RebasePlan` JSON file with the native tuple above. That command verifies generic history; native validation occurs through the commands below. Generic cancellation and Ready publication remain available through `rebase cancel/publish`.

```sh
bimv rebase start project.bimv --plan-json plan.json --transaction START_TX
bimv bimopen rebase inspect project.bimv --genesis G --checkpoint W
bimv bimopen rebase decide project.bimv --genesis G --checkpoint W \
  --resolutions-json choices.json --transaction DECISION_TX
bimv bimopen rebase apply project.bimv --genesis G --checkpoint CHOSEN_W \
  --model-transaction MODEL_TX --completion-transaction COMPLETION_TX \
  --allow-unvalidated --hash-workers auto
```

`G` and checkpoint placeholders are exact 64-digit CIDs; transaction placeholders are exact 32-digit IDs. Choices are an array such as `[{"conflict":"CONFLICT_CID","choice":"theirs"}]`, or `[]` for automatic replay, replacing the retained subset. Unknown fields, trailing JSON and invalid choices refuse. Regular, non-symlink inputs are bounded to 4 MiB before repository access. Inspect samples at most 1,000 conflicts/choices without record payloads and reports counts/truncation. It accepts Active checkpoints; use generic status for Ready/Cancelled state.

Each separate CLI invocation cold-opens its complete native baseline. The reusable Rust facade avoids repeating that native scan for successive compatible steps. `--hash-workers` configures independent replacement hashing for Applied writes; default remains serial. It does not parallelize native/core history inspection.

## Bounds and remaining qualification

All three endpoints must be clean Saved states. Any journal row, tombstone or journal header, including one outside changed neighborhoods, refuses. Checks preserve unknown supported metadata, family and blob bytes, empty values versus absence, and E/T/V moves grouped by local numeric ID. They enforce exact projected envelopes, mandatory metadata, supported versions, duplicate-placement exclusion and aggregate native counts/bytes. Bare numeric IDs still do not prove permanent identity; concurrent same-ID additions remain explicit conflicts.

Preview comparison, logical-key, point-probe, encoded-byte and staging bounds are shared across both endpoint passes and additional neighborhoods. Native previews, candidates, retained facade core tokens and choice buffers hold leases against the same session pending count/byte ledger. Historical helpers share that ledger. Per-call core preparation has independent maintenance/typed-history limits; temporary verifier allocations remain under those limits. These are logical accounting bounds, not allocator or RSS caps.

Core preparation and retained completion still perform complete selected immutable closure verification. No end-to-end delta-only latency, large-model rebase benchmark, or additional platform-runtime qualification follows from this addition. Existing 10M storage/write measurements qualify their own workloads only.

Selected merge revisions, preserve-merges, field-level resolutions, reference/geometry validation, stable identity migration, intentional empty revisions, signed reapplication and editor workflows remain unfinished. Owned edited whole-record choices are available separately through explicit adapter profile 2. The full specification, ambiguities and broader collaboration roadmap remain in force.
