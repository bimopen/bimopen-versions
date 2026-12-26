<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Model and retained-history durability

Status: experimental persistent implementation. New repositories have independent completed/prepared floors, immutable exact redo, guarded opening, completed-history recovery and an explicitly confirmed, policy-checked recovery of a retained proposed state. Broader administrative recovery, platform and power-loss qualification remain unfinished; this is not a stable-storage claim.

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

Decoder callbacks receive provisional events before the final checksum and EOF have been verified. Consumers must stage them privately and publish nothing from those callbacks. A valid stream proves exact bytes and framing; it proves neither preimage applicability, authorization, a committed operation, storage durability nor a complete repository. Completed-history reconstruction separately verifies preimages and full logical closure. Prepared-state recovery additionally checks exact content confirmation and the independent host-policy context described below; the stream itself supplies no authorization.

## Implemented guarded storage envelope and witness

The independent version-1 floor adds one canonical `metadata.storage` row over all four logical profiles. It binds the logical project/profile, a random physical replica identifier, sequence, previous floor identity, exact delta report and sorted table counts. Counts exclude the storage row itself. The independent `.bimv-storage` container retains checksummed prepared/completed `witness.json`, immutable `floors/<id>.json` and `redo/<digest>.delta`. Old binaries reject the three-row metadata inventory; old two-row repositories remain logically read-only. A legacy verified backup can be restored into a new protected replica; no automatic in-place adoption is performed.

An independently retained sequence and content-derived floor identity can detect selection of an older atomic database transaction. It does not independently prove arbitrary row membership under selective coherent rewriting. Complete-state membership commitments and incremental scrubbing require a separately qualified inventory design; a generation marker must not be described as such a proof. A verified full baseline plus retained, hash-linked exact deltas supplies reconstruction evidence only when every required segment remains available and is checked.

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
bimv storage status REPOSITORY
bimv storage recover SOURCE NEW_DESTINATION
bimv storage inspect-pending SOURCE
bimv storage recover-pending SOURCE NEW_DESTINATION \
  --trust-store ACCOUNT_TRUST --confirm CONFIRMATION
```

Status uses the read-only backend, performs no repair, and never creates missing evidence. Existing damaged/pending repositories produce a structured quarantine summary. Normal opening also inspects read-only before permitting mutable backend ownership. Missing/corrupt independent evidence on an open handle blocks working reads, writes, cached policy and exact replay acknowledgments; uncertainty poisons the handle until it is closed and inspected.

Completed recovery reconstructs every retained exact delta from empty genesis in isolated staging. Each sequential before-image must match. Decode callbacks remain uncommitted until checksum/counters/EOF, resulting project/profile, marker and counts validate. Full logical-history verification precedes canonical backup/restore into a new physical replica. A source-bound `recovery.json` is synced before the destination database becomes visible. Existing destinations are refused. The original database is never opened mutably; an unreadable or missing source database can be reconstructed if all required floor and redo evidence survives. Bounds are explicit and configurable.

Normal opening still refuses every prepared witness, including a native database already showing the proposed marker. Completed `storage recover` does not select an unresolved intention. Use the separate explicit workflow below; it leaves the original quarantined and publishes only into a new destination.

## Explicit prepared-state recovery

`Repository::prepare_storage_recovery` reconstructs the retained prior and proposed states in isolated staging and verifies their complete logical snapshots. Its opaque handle exposes write-denying repository references for inspection; interior-mutable writer APIs are denied too. An empty genesis has no prior repository. The source database is copied within a physical-file budget before any potentially repairing backend opens that private copy. No repairing backend opens the original.

The summary distinguishes `prior`, `proposed`, `ancestor`, `empty_genesis`, `unavailable` and `unexpected`. A known marker alone is insufficient: the complete logical snapshot must equal its reconstructed counterpart. Missing or unreadable native data can be classified `unavailable` when the retained evidence still reconstructs the proposal. A valid older native snapshot is accepted as `ancestor` only if its exact floor belongs to the retained prior chain, the original suffix deltas apply with matching preimages within the shared work budgets, and the resulting full snapshot equals the independently reconstructed proposal. An unrelated or mixed readable logical state is `unexpected` and cannot be published by this workflow. Limits abort rather than being treated as successful classification.

`storage inspect-pending` prints only the bounded summary. It includes project/physical replica, prior/proposed floor IDs and sequences, full snapshot IDs, actual-state classification and an exact confirmation digest. That digest binds the selected project, floors, snapshots, classification, and the complete raw source-file fingerprint or its absence. It is not a signature, secure display, human-presence proof or authorization grant. Reconstructing and inspecting is substantial bounded work, not a constant-time status query.

`storage recover-pending` requires that exact digest and an existing, independently managed `--trust-store`, including for an unsigned local draft. It never creates an empty replacement store or trusts roots from the copied repository. The source, new destination and account store must be disjoint. Each declared authority must match an independently pinned root, and every already known nonzero project-policy floor must occur in the candidate. Omitting such a domain is rejected. Compatible policy evidence from other domains is still durably learned when one domain or a pending-operation check fails, so a rejected recovery cannot erase a valid observed revocation.

If the account store has a pending policy operation for the project, recovery selects that exact retained operation automatically. Its original declaration/control/activation targets and exact records must already occur in the proposed repository. The coordinator does not project, re-sign or apply a missing policy operation. A different operation or incompatible remembered revocation leaves the barrier and evidence intact; there is no force-clear, implicit rebase or automatic choice between policy forks.

The coordinator first acquires an account guard to learn and validate policy evidence, then releases it before building the verified new replica and its `prepared-recovery.json` in private staging on the destination filesystem. It reacquires a guard and rechecks the latest independent floors, exact pending evidence and unchanged source before publishing the closed protected container and finalizing only the matching host operation. This phase can still perform bounded full source-fingerprint reads while holding the account guard; contention and end-to-end performance remain qualification work. No provider prompt or network operation occurs under that guard.

The original source remains byte-preserved and quarantined after success. Only the proposed state can be selected; inspection of the prior state is not a prior-state publication command. The destination has a new physical replica identity and preserves original logical revisions, signatures and receipts. The host receipt reports independent policy verification separately from shared admission, which remains false. Low-level core `publish_proposed` verifies content confirmation and source stability only: it is not fresh business authorization, organization identity, or shared admission. Hosts using that API directly must enforce their independent policy context.

A publication or later host-finalization error is not proof that nothing happened. The structured coordination result distinguishes `not_attempted`, `returned_success` and `uncertain`. If publication returned success but host finalization failed, preserve the reported operation and continue with `bimv trust recover NEW_DESTINATION --trust-store ACCOUNT_TRUST --operation OPERATION_ID`. Do not overwrite the destination or clear the original barrier. For an uncertain publication, inspect any reserved destination before choosing a fresh destination for an exact retry. See [host trust](HOST-TRUST.md).

Recovery exposes `--max-floors` (10,000), `--max-redo-bytes` (8 GiB), all maintenance limits, and `--max-database-bytes` (8 GiB) for prepared inspection/recovery. The floor and redo-work budgets charge the reconstructed prior chain, the proposed transition and any additional ancestor-suffix replay; physical snapshot copying and full snapshot inspections have separate bounds. Maintenance snapshot budgets remain separate; ten million model records can exceed the default ten-million-object allowance because immutable nodes and blobs are additional objects. Cooperative duration limits apply to individual preparation, staging and revalidation phases; they are not one hard end-to-end timeout and cannot cancel blocked OS I/O.

Native reconstruction and destination staging directories are created with mode `0700` atomically on Unix before model bytes are written. On Windows the caller must supply account-private temporary and destination-parent locations; this helper is not the account store's qualified ACL adapter. The selected source and destination parents remain trusted-directory preconditions on every platform.

## Recovery boundaries

Read the independent witness before accepting a backend-repaired view. Diagnostic opening should preserve the suspect database and sidecars. Where the backend cannot inspect without repair, recovery must operate in isolated staging and verify the independent floor before publishing a new working container.

A completed acknowledged floor paired with its exact preceding database state can be rolled forward only using retained, verified original deltas and matching preimages. This restores historical effects and original revision/signature/transaction bytes; it must not re-sign or re-run a business operation under new assumptions.

Storage diagnostics report `busy` when another process owns the
database. The owner lock can clear on retry. A pending intention or
inconsistent durable evidence produces a separate quarantine status.

A merely prepared intention whose database still matches its prior state is different. Automatically applying that intention could bypass current host-policy recovery checks after a competing revocation. The explicit proposed-state workflow checks the independent policy floors and any exact retained host operation before new-replica publication. Incompatible contexts remain quarantined; this does not supply a general administrative fork-resolution procedure.

A database matching the proposed next marker still needs complete snapshot/closure checks. Prepared recovery publishes a separate new replica rather than finalizing the original witness in place. Mixed data, unrelated identities, deeper rollback without contiguous retained evidence, missing/corrupt redo or a missing required witness must fail closed. Never silently rebaseline a guarded database or choose an older witness because it parses successfully.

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
- Extend the implemented prior/proposed classification and exact host-operation checks across all operation/profile combinations, concurrent policy changes and publication/finalization failure boundaries. Preserve competing revocations and distinguish acknowledged effects from unresolved intentions.
- Qualify explicit legacy adoption, old archive compatibility, new-replica restore, no-overwrite publication and concurrent pinned backup while later writes advance.
- Extend the measured 100k/1M/10M opaque-record guarded commits to repeated, heterogeneous native-model and long-history workloads; no full-model scan per ordinary edit. Qualify actual persistence and recovery independently on each supported platform. See the source-bound [protected-storage measurements](benchmarks/guarded-storage-2026-10-23.json).

See [open contracts](OPEN-QUESTIONS.md), [implementation status](IMPLEMENTATION.md) and the [local storage profile](LOCAL-STORE-PROFILE.md). No completed shared-collaboration or stable-storage claim follows from this experimental layer.

## Linux file growth refusal during a save

At `aaeaa16`, a Linux probe saved a 96 KiB opaque baseline and attempted
an 8 MiB update with a per-process `RLIMIT_FSIZE` of 2 MiB. The limit
applied only to the saving subprocess. Its file-size signal was ignored
so the CLI could report the kernel's `EFBIG` error normally. The initial
repository database was 266,240 bytes. The update returned an error
without a success receipt. On reopening, the independent witness
digest and exact branch head matched their pre-attempt values, and
the baseline export matched its original bytes.

Removing the limit and retrying the original transaction admitted it
once. A second retry replayed the receipt and the 8 MiB export matched
the original bytes. This checks an operating-system file-growth
refusal in the tested save path. Volume-wide `ENOSPC`, late failure
during durable publication, power-loss behavior and other filesystems
require separate qualification.

## Linux capacity error during completion publication

At `49903ef`, a Linux probe traced a successful 3 MiB opaque update
to identify the system call that replaces the prepared witness with
the completed witness. A second run injected one `ENOSPC` result
into that call. The native database already contained the proposed
state. The save reported `storage_uncertain` with
`recovery_required`, and normal opening reported quarantine.

Inspection verified the exact proposed state. Explicit recovery
with its confirmation digest published a new replica while keeping
the source database and witness byte-identical to their post-failure
images. The recovered head matched the unfaulted control. Retrying
the original transaction in the new replica replayed its receipt,
and export reproduced the original 3 MiB exactly.

This isolates one late publication failure on Linux. It does not
simulate simultaneous space exhaustion in every repository file or
establish real power-loss behavior.

A follow-up Linux probe injected `ENOSPC` while moving the recovered
database into its reserved destination. The coordinated CLI result
exposed `storage_uncertain`, `recovery_required`, and an uncertain
repository write status. The reserved destination could not be opened
as a repository. The source database and witness were byte-identical
to their pre-recovery images and remained quarantined. Using the same
verified confirmation with a fresh destination recovered the expected
revision, replayed the original transaction receipt and restored the
1 MiB update exactly. The aborted destination was left for inspection.
