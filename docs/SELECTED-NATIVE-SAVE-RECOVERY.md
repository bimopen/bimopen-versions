# Selected native-save recovery owner

SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
SPDX-License-Identifier: AGPL-3.0-or-later

Experimental local-storage API: `repository::session::journal::recovery`. It provides selected immutable recovery and explicit continuation; it does not implement an editor save workflow or shared confirmation.

## Read-only reconstruction

`SelectedNativeSave::open` accepts an explicitly selected immutable journal revision, lane, expected project, consumer, generation, complete local-draft capabilities and explicit resource limits. It bounded-reads the supported `GBNJS001` row and fully validates the original immutable native baseline. It reconstructs the exact original batch and journal template; pending-envelope equality recomputes the actual private native request commitment rather than trusting a stored digest.

The real typed `retained_journal_intent` must return a genuine `VerifiedJournalIntent`. No admission or commit method substitutes for this lookup. A typed native retained receipt proves the model; the completion request uses the genuine observed model CID, exact stage predecessor and pending-record preimage. Both receipt lookup and actual completion transition proof are mandatory. A selected revision that merely inherits the row is insufficient.

The returned owner privately retains its `NativeEditSession`, `PreparedNativeBatch`, `PreparedJournal` and actual `VerifiedJournalIntent`. These types own their association and pending leases; no self-referential pointers or unsafe code are required. The owner exposes observations and context checks, with no mutable session/index escape or imported proof constructor.

`SelectedSaveFacts` distinguishes observed `PendingNoModel`, `ModelOnly` and `Completed`. The facts are copied diagnostics, not authority, editor consumption or a proof that independently retained requests originated atomically. A pending selection may discover a later exact completed outcome. No observation reserves an identifier or authorizes cancellation. `PendingNoModel` does not prove that the completion transaction is absent.

## Explicit continuation

`resume_atomic` is separate from opening:

- An observed pending owner may invoke the existing capability-guarded atomic model/outcome pair writer. Its retained-first checks still reject model-only progress, stale heads and transaction collisions without publishing a missing counterpart.
- A model-only owner may only inspect retained historical correspondence. It never records a missing completion automatically.
- A completed owner may only verify the retained pair. Absence is an error, never permission to create another model or outcome.

A competing exact pair can become verified historical success without advancing the owner's original cached cursor. A genuinely fresh durable pair acknowledgment advances native evidence through the existing writer path. Only fixed Copy fact assignments occur afterward: no fallible I/O, parsing, guard or allocation is introduced after that acknowledgment. Repeated continuation preserves the original transaction IDs, branch, message, preimages and bytes.

An existing external editor/index owner is never adopted, rewound or cleared. The recovered owner's baseline is its own cursor. A successful local draft remains unattributed and supplies no shared confirmation, trusted capture completeness, semantic validation or working-file materialization.

## Bounds and lifecycle

The constructor enforces checked conservative logical staging before variable frame copying:

```text
64 * actual frame bytes
+ SessionLimits.max_pending_bytes
+ SessionLimits.max_preimage_bytes
+ 64 KiB
<= SelectedSaveLimits.max_staged_bytes
```

The bounded read cap derives from the remaining allowance and the journal envelope cap. The native preparation, journal template and fixed verified-intent token retain three shared pending leases for the owner's lifetime. Native limits are not widened. These are per-owner/session limits, not one global budget covering all independently opened owners. Default limits leave a frame allowance of approximately 5.5 MiB under the 512 MiB combined recovery setting; the separate journal profile ceiling is not a promise that every frame fits every shared budget.

Full baseline identity/parser state, core replay/tree scratch, allocator slack, caches and total process RSS remain separate scopes. This API does not claim a process-memory meter. Live-handle physical-byte comparisons bracket `open` and historical continuation; opening/shutting down the underlying repository backend is a separate lifecycle scope. A closed-path diagnostic uses its own closed-handle baseline.

Missing original model/journal branches refuse without recreation. Ordinary dirty native archive behavior remains available; the clean Saved restriction of independent indexed sessions is unchanged. There is no lane discovery, reusable pending queue, exclusive lane authority, cancellation protocol, branch-deletion recovery, codec migration, editor-consumption protocol, authentication or shared-admission implementation here. Unsupported profiles refuse explicitly.

## Qualification boundary

The selected-owner implementation is integrated with the complete workspace. See [implementation status](IMPLEMENTATION.md) for the executed, source-bound local qualification and its platform boundaries.

The selected-owner suite contains **22 cases**: fifteen adapted read-only recovery cases and seven continuation/ownership cases. They cover full close/reopen, explicit fresh atomic continuation with an independent complete raw snapshot oracle, lost acknowledgment, both partial-retention directions including a model-only write after opening, completion transaction occupancy, stale heads, exact two-owner retry, context/full-format guards, exact/one-below/overflow resource limits, the two-versus-three pending-lease boundary, real guarded source-head rewind, dirty native compatibility and malformed/falsified evidence rejection. Live backend byte comparisons, witness and complete backup snapshots check read-only construction/historical retry and aborted publication.

Legacy adversarial corruption fixtures test intrinsic transition-proof rejection only; they deliberately remove protected-storage evidence and do not qualify protected corruption recovery or physical power-loss behavior. Linux checks, cross-compilation, other-platform runtime, long history, geometry and performance/capacity qualification remain distinct.
