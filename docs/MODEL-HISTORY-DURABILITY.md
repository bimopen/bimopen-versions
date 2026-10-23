<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Model and retained-history durability

Status: implementation in progress. The current mutation recorder is a prerequisite, not a durable independent model/history floor. The demonstrated backend rollback remains a release blocker. Do not infer stable recovery from the codec, captured changes, immediate commits, successful hashes, or earlier host-policy protection.

## Observed failure and required outcome

An abrupt-exit probe retained two acknowledged local model revisions. Damaging the selected native commit-slot checksum allowed the backend to reopen the preceding internally consistent revision. Ordinary graph verification accepted that older graph. A valid older database does not prove preservation of the last acknowledged work.

For an independently remembered model/history checkpoint, normal opening and exact receipt replay must either expose the required acknowledged state or report quarantine/uncertainty. They must never silently acknowledge an older recovered state as current. Backend repair alone cannot establish this property. Production code must use supported backend interfaces rather than parse private file-header offsets.

All authoritative namespaces require coverage: every retained object, including unreachable history; transaction receipts; branch references; authority roots, controls and proposals; branch identities; resources, descriptors, realizations and their indexes; credential reservations and enrollment receipts; project/profile metadata. Disposable verification scratch databases are excluded.

## Implemented recording boundary

`NativeDatabase` owns the native backend without a production raw-writer escape. `NativeWrite` owns the native transaction and a private bounded sequential mutation stream. Its logged tables expose existing read operations and explicit insert/remove operations; they do not expose unchecked mutable tables, reservation writes, mutable cursors or a raw transaction.

The recorder preserves table creation, typed raw keys, exact previous values and exact replacement values. Missing values differ from present empty values. Repeated changes to one key retain their original order. Equal-value writes and removing an absent row make no mutation event. A recording/native mutation error poisons the transaction even if an internal caller handles the error; the transaction cannot then commit a partial operation. Dropping a prepared write aborts it.

All four existing logical profiles use the boundary, including deferred policy writes, ordinary drafts, paired model/workspace publication, complete replica intake and staged restore. Capture finishes and flushes before native commit, and a successful capture observation is published only after native commit succeeds. This changes neither legacy metadata/table inventory nor immutable object/revision/request encodings. It provides no persistent anchor and no new acknowledgement guarantee.

The spool is temporary, may be buffered, and is deleted after the operation. It is not independently synced or retained recovery evidence. Capturing mutations does not yet prevent backend fallback, quarantine an old database, or recover a lost acknowledged revision. The independent witness, guarded storage envelope and recovery integration described below remain unfinished.

Native capture has separate implementation ceilings: 50 million events, 4,096 bytes per key, 1 GiB per raw value, 8 GiB per stream and 64 existing/new table names in the native inventory. Existing request/profile/adapter limits still apply first and can be much lower. These are byte/count ceilings, not RSS guarantees, reserved disk capacity or supported production workloads. The versioned portable codec defaults to a smaller value ceiling; callers must select reviewed limits for their schema.

## Portable mutation codec

`storage_delta` is a version-1 canonical stream with typed table/key framing, before/after value presence, terminal counters, a domain-separated SHA-256 identity and strict EOF. Limits precede payload allocations and writes where possible. Failed/partial encoders cannot finish successfully. No archive path or executable instruction is accepted.

Decoder callbacks receive provisional events before the final checksum and EOF have been verified. Consumers must stage them privately and publish nothing from those callbacks. A valid stream proves exact bytes and framing; it proves neither preimage applicability, authorization, a committed operation, storage durability nor a complete repository. A later recovery coordinator must independently establish those properties.

## Guarded storage envelope and witness: remaining implementation

The independent floor must be an explicitly versioned local storage envelope over every supported logical profile. It must distinguish physical replica identity from logical project identity. Existing immutable logical IDs and signed preimages remain unchanged. Old binaries must reject the guarded inventory instead of ignoring it.

An independently retained generation plus unique commit token can detect selection of an older atomic database transaction. It does not independently prove arbitrary row membership under selective coherent rewriting. Complete-state membership commitments and incremental scrubbing require a separately qualified inventory design; a generation marker must not be described as such a proof. A verified full baseline plus retained, hash-linked exact deltas supplies reconstruction evidence only when every required segment remains available and is checked.

Every mutation, including metadata/profile upgrades and object/transaction-only intake, must participate. Normal reads, exact retained replays and cached policy results must be blocked on a quarantined or uncertain handle. Protecting only the CLI or only ordinary model commits is insufficient.

Proposed ordered protocol:

1. Acquire the model coordinator in one documented lock order compatible with the independent host-policy coordinator. Validate the actual native state against the last completed independent floor before returning working data or replay receipts.
2. Validate and stage the complete operation. Capture its canonical exact row/schema delta without scanning the whole model for an ordinary edit.
3. Retain bounded redo chunks, sync their content, then atomically publish and sync a prepared witness binding physical replica, project/profile, prior and proposed sequence/token, delta digest/length, operation context and baseline lineage.
4. Commit the same model/history transition and proposed marker atomically using native immediate durability and two-phase commit.
5. Verify the committed marker/postimages, durably finalize the independent completed floor, and only then acknowledge success or publish disposable caches.

Any uncertain error after prepared-witness publication must retain evidence and poison the handle. A backend commit error is not proof of rollback. Cooperative deadlines cannot interrupt an operating-system I/O call; late errors can require inspection/recovery rather than a new guessed request.

## Recovery boundaries

Read the independent witness before accepting a backend-repaired view. Diagnostic opening should preserve the suspect database and sidecars. Where the backend cannot inspect without repair, recovery must operate in isolated staging and verify the independent floor before publishing a new working container.

A completed acknowledged floor paired with its exact preceding database state can be rolled forward only using retained, verified original deltas and matching preimages. This restores historical effects and original revision/signature/transaction bytes; it must not re-sign or re-run a business operation under new assumptions.

A merely prepared intention whose database still matches its prior state is different. Automatically applying that intention could bypass current host-policy recovery checks after a competing revocation. It requires explicit coordinated recovery or quarantine; the recorder does not resolve that open cross-store contract.

A database matching the proposed next marker needs exact postimage/closure checks before witness finalization. Mixed data, unrelated identities, deeper rollback without contiguous retained evidence, missing/corrupt redo or a missing required witness must fail closed. Never silently rebaseline a guarded database or choose an older witness because it parses successfully.

A latest-delta-only log cannot recover arbitrary older corruption. Define retained redo and independently verified checkpoint policy before claiming broader recovery. Pruning requires verified durable coverage; it cannot silently remove the only evidence needed to restore acknowledged history.

A restored archive creates a new physical replica in a new destination. It retains logical history and signatures, establishes an explicit verified local baseline, and does not overwrite an existing replica's known floor. Restore publication must include the complete guarded container, not only the database file. Legacy adoption can establish only the current verified baseline; it cannot prove that earlier acknowledged data had never been lost.

Rollback of the database together with every independent newer floor cannot be discovered without another surviving anchor. A fully compromised account can delete or replace its own evidence. Those limits remain explicit.

## Required qualification before closing the blocker

- Reproduce the acknowledged old-slot fallback and replacement by an earlier valid database image. Require the last acknowledged history or explicit quarantine, never silent old-state success.
- Exercise every native writer/profile, deferred prepare/drop/commit, exact replay, paired publication and object/transaction-only intake.
- Inject faults and abrupt process termination at redo sync, prepared publication, database commit, completed-floor sync and acknowledgement boundaries. Do not execute cleanup before preserving crash images.
- Cover missing/torn/corrupt witnesses and chunks, unrelated replica identity, mixed preimages, deeper rollback, capacity exhaustion and I/O failures.
- Retain competing-policy recovery checks; distinguish acknowledged effects from unresolved intentions.
- Qualify explicit legacy adoption, old archive compatibility, new-replica restore, no-overwrite publication and concurrent pinned backup while later writes advance.
- Measure small-edit capture/commit work on large retained models; no full-model scan per local edit. Qualify actual persistence and recovery independently on each supported platform.

See [open contracts](OPEN-QUESTIONS.md), [implementation status](IMPLEMENTATION.md) and the [local storage profile](LOCAL-STORE-PROFILE.md). No completed shared-collaboration or stable-storage claim follows from this preparatory layer.
