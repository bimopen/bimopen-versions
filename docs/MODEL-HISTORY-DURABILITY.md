<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Model and retained-history durability

Status: experimental persistent implementation. New repositories have an independent completed/prepared floor, immutable exact redo, guarded opening and explicit completed-history recovery. Pending-intent coordination and platform/power-loss qualification remain release blockers; this is not a stable-storage claim.

## Observed failure and required outcome

An abrupt-exit probe retained two acknowledged local model revisions. Damaging the selected native commit-slot checksum allowed the backend to reopen the preceding internally consistent revision. Ordinary graph verification accepted that older graph. A valid older database does not prove preservation of the last acknowledged work.

For an independently remembered model/history checkpoint, normal opening and exact receipt replay must either expose the required acknowledged state or report quarantine/uncertainty. They must never silently acknowledge an older recovered state as current. Backend repair alone cannot establish this property. Production code must use supported backend interfaces rather than parse private file-header offsets.

All authoritative namespaces require coverage: every retained object, including unreachable history; transaction receipts; branch references; authority roots, controls and proposals; branch identities; resources, descriptors, realizations and their indexes; credential reservations and enrollment receipts; project/profile metadata. Disposable verification scratch databases are excluded.

## Implemented recording boundary

`NativeDatabase` owns the native backend without a production raw-writer escape. `NativeWrite` owns the native transaction and a private bounded sequential mutation stream. Its logged tables expose existing read operations and explicit insert/remove operations; they do not expose unchecked mutable tables, reservation writes, mutable cursors or a raw transaction.

The recorder preserves table creation, typed raw keys, exact previous values and exact replacement values. Missing values differ from present empty values. Repeated changes to one key retain their original order. Equal-value writes and removing an absent row make no mutation event. A recording/native mutation error poisons the transaction even if an internal caller handles the error; the transaction cannot then commit a partial operation. Dropping a prepared write aborts it.

All four existing logical profiles use the boundary, including deferred policy writes, ordinary drafts, paired model/workspace publication, complete replica intake and staged restore. Capture finishes and flushes before native commit. In protected repositories success and disposable caches are published only after independent completed-floor publication. Immutable object/revision/request encodings and logical backup archives remain unchanged.

The initial spool is temporary and deleted after the operation. Before a protected native commit, its complete canonical stream is copied, decoded, checked and synced into retained immutable redo. The prepared witness is then durably published. The spool alone is never treated as durable evidence.

Native capture has separate implementation ceilings: 50 million events, 4,096 bytes per key, 1 GiB per raw value, 8 GiB per stream and 64 existing/new table names in the native inventory. Existing request/profile/adapter limits still apply first and can be much lower. These are byte/count ceilings, not RSS guarantees, reserved disk capacity or supported production workloads. The versioned portable codec defaults to a smaller value ceiling; callers must select reviewed limits for their schema.

## Portable mutation codec

`storage_delta` is a version-1 canonical stream with typed table/key framing, before/after value presence, terminal counters, a domain-separated SHA-256 identity and strict EOF. Limits precede payload allocations and writes where possible. Failed/partial encoders cannot finish successfully. No archive path or executable instruction is accepted.

Decoder callbacks receive provisional events before the final checksum and EOF have been verified. Consumers must stage them privately and publish nothing from those callbacks. A valid stream proves exact bytes and framing; it proves neither preimage applicability, authorization, a committed operation, storage durability nor a complete repository. The implemented completed-history coordinator independently checks those properties for retained completed effects; pending-intent policy coordination remains future work.

## Implemented guarded storage envelope and witness

The independent version-1 floor adds one canonical `metadata.storage` row over all four logical profiles. It binds the logical project/profile, a random physical replica identifier, sequence, previous floor identity, exact delta report and sorted table counts. Counts exclude the storage row itself. The independent `.gitb-storage` container retains checksummed prepared/completed `witness.json`, immutable `floors/<id>.json` and `redo/<digest>.delta`. Old binaries reject the three-row metadata inventory; old two-row repositories remain logically read-only. A legacy verified backup can be restored into a new protected replica; no automatic in-place adoption is performed.

An independently retained generation plus unique commit token can detect selection of an older atomic database transaction. It does not independently prove arbitrary row membership under selective coherent rewriting. Complete-state membership commitments and incremental scrubbing require a separately qualified inventory design; a generation marker must not be described as such a proof. A verified full baseline plus retained, hash-linked exact deltas supplies reconstruction evidence only when every required segment remains available and is checked.

Every mutation, including metadata/profile upgrades and object/transaction-only intake, must participate. Normal reads, exact retained replays and cached policy results must be blocked on a quarantined or uncertain handle. Protecting only the CLI or only ordinary model commits is insufficient.

Implemented ordered protocol:

1. Acquire the model coordinator in one documented lock order compatible with the independent host-policy coordinator. Validate the actual native state against the last completed independent floor before returning working data or replay receipts.
2. Validate and stage the complete operation. Capture its canonical exact row/schema delta without scanning the whole model for an ordinary edit.
3. Retain one bounded complete redo stream per native transaction and sync it. Publish immutable prior/next floors, then atomically replace and sync the prepared witness. Floors bind physical replica, project/profile, sequence, previous floor hash, delta report and sorted table counts. There is no separate commit-token or typed business-operation field.
4. Commit the same model/history transition and proposed marker atomically using native immediate durability and two-phase commit.
5. Verify the committed marker and table counts, durably finalize the independent completed floor, and only then acknowledge success or publish disposable caches. Full graph closure is separately verified during maintenance and completed-history recovery; the live marker is not an arbitrary-row membership proof.

Any uncertain error after prepared-witness publication must retain evidence and poison the handle. A backend commit error is not proof of rollback. Cooperative deadlines cannot interrupt an operating-system I/O call; late errors can require inspection/recovery rather than a new guessed request.

## Available commands

```text
gitb storage status REPOSITORY
gitb storage recover SOURCE NEW_DESTINATION
```

Status uses the read-only backend, performs no repair, and never creates missing evidence. Existing damaged/pending repositories produce a structured quarantine summary. Normal opening also inspects read-only before permitting mutable backend ownership. Missing/corrupt independent evidence on an open handle blocks working reads, writes, cached policy and exact replay acknowledgments; uncertainty poisons the handle until it is closed and inspected.

Completed recovery reconstructs every retained exact delta from empty genesis in isolated staging. Each sequential before-image must match. Decode callbacks remain uncommitted until checksum/counters/EOF, resulting project/profile, marker and counts validate. Full logical-history verification precedes canonical backup/restore into a new physical replica. A source-bound `recovery.json` is synced before the destination database becomes visible. Existing destinations are refused. The original database is never opened mutably; an unreadable or missing source database can be reconstructed if all required floor and redo evidence survives. Bounds are explicit and configurable.

All prepared witnesses currently remain quarantined, including a database already showing the proposed marker. `storage recover` deliberately refuses these unresolved intentions. A future policy-aware coordinator must decide how to complete them without bypassing independently learned revocations. Do not treat this refusal as completed availability qualification.

## Recovery boundaries

Read the independent witness before accepting a backend-repaired view. Diagnostic opening should preserve the suspect database and sidecars. Where the backend cannot inspect without repair, recovery must operate in isolated staging and verify the independent floor before publishing a new working container.

A completed acknowledged floor paired with its exact preceding database state can be rolled forward only using retained, verified original deltas and matching preimages. This restores historical effects and original revision/signature/transaction bytes; it must not re-sign or re-run a business operation under new assumptions.

A merely prepared intention whose database still matches its prior state is different. Automatically applying that intention could bypass current host-policy recovery checks after a competing revocation. It requires explicit coordinated recovery or quarantine; the recorder does not resolve that open cross-store contract.

A database matching the proposed next marker needs exact postimage/closure checks before witness finalization. Mixed data, unrelated identities, deeper rollback without contiguous retained evidence, missing/corrupt redo or a missing required witness must fail closed. Never silently rebaseline a guarded database or choose an older witness because it parses successfully.

A latest-delta-only log cannot recover arbitrary older corruption. Define retained redo and independently verified checkpoint policy before claiming broader recovery. Pruning requires verified durable coverage; it cannot silently remove the only evidence needed to restore acknowledged history.

Completed recovery captures a named source floor, not unseen newer state. The independent witness is rechecked before publication; concurrent source changes abort the attempt. Callers should quiesce the source. The report is local integrity/provenance evidence, not an authenticated remote admission receipt.

A restored archive creates a new physical replica in a new destination. It retains logical history and signatures, establishes an explicit verified local baseline, and does not overwrite an existing replica's known floor. Restore publication must include the complete guarded container, not only the database file. Legacy adoption can establish only the current verified baseline; it cannot prove that earlier acknowledged data had never been lost.

Repository and parent directories must be trusted local directories. These helpers reject final symlink/nonregular evidence but do not implement the separate account store's ownership/DACL/ancestor protections. Checksums and publication ordering protect the stated recovery contract, not against an actor able to rewrite the entire repository and sidecars.

Rollback of the database together with every independent newer floor cannot be discovered without another surviving anchor. A fully compromised account can delete or replace its own evidence. Those limits remain explicit.

## Remaining qualification before closing the blocker

- Reproduce the acknowledged old-slot fallback and replacement by an earlier valid database image. Require the last acknowledged history or explicit quarantine, never silent old-state success.
- Exercise every native writer/profile, deferred prepare/drop/commit, exact replay, paired publication and object/transaction-only intake.
- Inject faults and abrupt process termination at redo sync, prepared publication, database commit, completed-floor sync and acknowledgement boundaries. Do not execute cleanup before preserving crash images.
- Cover missing/torn/corrupt witnesses and chunks, unrelated replica identity, mixed preimages, deeper rollback, capacity exhaustion and I/O failures.
- Retain competing-policy recovery checks; distinguish acknowledged effects from unresolved intentions.
- Qualify explicit legacy adoption, old archive compatibility, new-replica restore, no-overwrite publication and concurrent pinned backup while later writes advance.
- Extend the measured 100k/1M/10M opaque-record guarded commits to repeated, heterogeneous native-model and long-history workloads; no full-model scan per ordinary edit. Qualify actual persistence and recovery independently on each supported platform. See the source-bound [protected-storage measurements](benchmarks/guarded-storage-2026-10-23.json).

See [open contracts](OPEN-QUESTIONS.md), [implementation status](IMPLEMENTATION.md) and the [local storage profile](LOCAL-STORE-PROFILE.md). No completed shared-collaboration or stable-storage claim follows from this experimental layer.
