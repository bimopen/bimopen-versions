<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Implementation status

Updated 2026-10-23. The implementation goal is a stable, reliable, performant collaboration and version-control engine. This document records delivered behavior and remaining work; the initial storage foundation is not completion of the product.

## Implemented foundation

- Rust workspace with an independent `gitb-core` library and `gitb` CLI, licensed AGPL-3.0-or-later.
- Portable 128-bit identifiers, strict lowercase textual encoding, canonical binary content and SHA-256 identities, known-answer vectors.
- Deterministic immutable model trees with incremental path copying and linear initial bulk construction. Model versions share unchanged content.
- Native packed transactional storage with immutable local revisions, parent history, local branches, and historical point reads.
- Conditional branch updates, whole-changeset atomicity, exact element preconditions, and project-scoped idempotent transaction retries.
- Immediate local database durability; exclusive native repository ownership; directory relocation without absolute-path dependencies.
- Configurable changeset limits, CLI input byte bound, content hash checks, explicit unattributed-draft receipts, and capability reporting.
- Full structural inspection with disk-backed reusable summaries, dependency-closure and receipt validation, and explicit work budgets.
- Pinned canonical full-history backups, known-checkpoint matching, staged restore into a new repository, and protection against replacing existing destinations.
- Portable Ed25519 signing/provider boundaries, signed credential controls, immutable typed actions, exact-context confirmations, and public evidence inspection against caller-pinned trust. See [identity and actions](IDENTITY-AND-ACTIONS.md) for the separate historical, presented-policy, and shared-admission boundaries.

- Explicit atomic upgrade to a persistent public authority journal, preserving existing draft identities; immutable controls/proposals, exact retries, and separate current-policy decisions.
- Transactional remembered-checkpoint guards, independently pinned CLI project identity, bounded atomic batches with one historical policy pass, and full profile-2 journal backup/restore.
- Portable exact opaque-edit preimages, declared read/resource closure, scoped empty-branch commitment, and fixed conformance vectors.
- Atomic signed local realization with stable branch/domain bindings, fixed signed-profile limits, actual read preconditions, strict whole-head/policy comparisons, deduplicated typed resources, normalized descriptors, and revocation-aware exact successful retries.
- Explicit native profile-3 upgrade preserving old revision and signature identities; complete profile-3 inspection, pinned backup, and staged restore. See [signed realization](SIGNED-REALIZATION.md) for its local authority and declared-closure scope.

- Signed proof-mode activation, public new-key possession and separate-device endorsements, atomic enrollment/rotation/recovery controls, known-device requirements for new realizations, and permanent project-wide root/subject/device reservations.
- Explicit native profile-4 migration preserving historical IDs, full fourteen-table verification and pinned backup/restore, with signed activation retained in every domain.
- Separate protected software-key manager with explicit desktop native adapters, sealed project/owner/device records, public pending handles, bounded cancellation/lock management and isolated fake-store qualification. One explicitly authorized disposable Linux native-entry roundtrip has passed; other desktop native-entry runtime, reboot persistence and deployment qualification remain open. See [credential lifecycle](CREDENTIAL-LIFECYCLE.md).

- Independent host-local root confirmation, durable known-policy floors, mandatory authenticated CLI selection, short store guards, bounded offline policy proofs, and exact two-store policy recovery. A protected redo witness detects or repairs older database headers without silently losing a learned floor. See [independent host trust](HOST-TRUST.md) for the account threat boundary.
- Native policy preparation performs actual profile and project-wide reservation checks before a durable host pending intent; aborted preparations publish no policy/cache changes. A borrowed verified-checkpoint API avoids full policy-history copies in the coordinated action path.

No supplied name, email, machine address, or local path is accepted as verified authorship. This layer preserves drafts while the credential and admission systems are being built.

## Executed checks

Local Linux x86-64 checks use Rust 1.99.0. The integrated host-trust workspace suite passes 368 tests with no failures. Six tests are ignored by the ordinary runner: five subprocess workers are invoked by their parent process-termination tests, and the native-vault mutation test was separately executed once under explicit authorization. The portable no-native-storage suite passes 109 library tests and eight dossier integration tests; the credential manager additionally passes 23 fake-store tests with native features disabled. Workspace formatting and Clippy across all targets pass with warnings denied. Final integrated Android ARM64 and Windows GNU checks pass; portable core and default-feature credential-provider WebAssembly checks also pass. These local checks are separate from hosted CI and device/runtime qualification. The single authorized local Linux native-entry result is described below; no Windows/macOS native-entry or reboot-persistence result is claimed.

The previous credential-lifecycle milestone passed 294 workspace tests; the earlier persistent-evidence milestone passed 146 workspace tests and 65 portable library tests. Those counts are historical context. Current executed coverage includes:

- Workspace unit and integration tests for history, branch isolation, canonical identity, deterministic tree shape, randomized edits against an ordered-map reference, empty-versus-absent values, retries, conflicts, rollback, limits, and concurrent conditional writers.
- Subprocess termination before commit and after a durable commit; reopened data and idempotent retry identity verified. The ignored subprocess-worker function is invoked by these parent tests, not an omitted acceptance scenario.
- Stored payload corruption detected by content hashing.
- A corrupted retry index cannot acknowledge a missing or mismatched revision; idempotent receipts verify their immutable revision context without scanning the model.
- Synthetic backend injection of capacity/write and flush failures: no local-durable receipt is emitted when persistence fails. These tests are not physical power-loss qualification.
- Malformed canonical headers, optional tags, truncated data, oversized lengths, and trailing bytes are rejected.
- CLI end-to-end draft creation/read/retry, error-channel behavior, malformed requests, and explicit unimplemented capabilities.
- Ed25519 known-answer vectors, strict signatures/keys, faulty-provider rejection, signing-session lock/expiry, signed control confirmation, role and domain isolation, historical revocation, policy ancestry, exact action/approval binding, dossier trust/checkpoint checks, and CLI public-evidence inspection.
- Journal upgrade/reopen and independent restore preserve unattributed history and exact signed envelopes; hostile archive checkpoints, table omissions, combined quotas, and a concurrent authority update during backup are checked.
- Journal controls and proposals retain original identities after revocation; wrong project/root, conflicting action IDs, known rollback/forks, malformed batch items and duplicate batch IDs fail. Atomic historical batches have instrumented linear control-replay coverage.
- Process-kill boundaries and synthetic capacity/flush errors cover journal upgrade, registration, controls and proposal/batch persistence, without claiming physical power-loss qualification.
- Signed-realization process-termination checks exercise before migration, after successful migration, and after acknowledged realization; reopening verifies retained history and retrieves the original successful receipt. Seven signed-storage failure modes cover write/flush errors without a false durable acknowledgment. These do not simulate physical power loss at every storage instruction.
- Native signed-realization tests for exact request/resource binding, independent action/transaction IDs, read-only preconditions, atomic failed writes, stable branch identities, competing branch heads, known-checkpoint guards, fixed signed limits, and retries after revocation.
- Forged result trees with coherently changed receipt links are rejected; complete retained declared resource graphs are checked, including unused resource entries. Shared payload verification avoids hashing the same stored resource for every historical descriptor.
- Nine cross-layer signed-edit integration checks, plus CLI coverage, exercise real local model updates, resource deduplication, proposal-versus-realization distinctions, source-deleted independent profile-3 restore/re-export, and all twelve tables under concurrent pinned backup. A checksum-recomputed reverse-index forgery and a restrictive resource cap fail restore without publishing a destination or retaining staging output.
- A regression check verifies that an exact authoritative-byte quota does not incorrectly consume the separate transition-overlay scratch allowance; a restrictive scratch quota still rejects bounded work explicitly.
- Signed credential activation and public enrollment/rotation/recovery tests cover distinct roles, proof/endorsement substitution, consumed challenges, exact known devices, cross-domain historical collisions, unknown legacy devices, complete signed activation sets, and preserved pre-activation retries.
- Fourteen-table V4 backup/restore, source-deletion recovery, concurrent policy updates during a pinned backup, checksum-recomputed credential/challenge forgery, stripped-profile downgrade and forged post-activation realization eligibility are checked.
- Lifecycle capacity/flush injection covers upgrade, activated-domain registration, enrollment, rotation and recovery; process-kill checks cover five completed lifecycle boundaries. These are not physical power-loss qualification.
- Protected-key manager tests use isolated fake stores; CLI tests verify zero store reads for invalid intent, separate-device public proof transfer, exact confirmations, permanent reservations and durable no-overwrite public locator publication before an uncertain external write. Negative signing subprocess tests use an unusable Linux secret-service endpoint.
- One separately authorized local Linux native-entry roundtrip passed creation/readback, new-backend unlock, signing/verification, lock rejection, deletion and confirmed absence. It was not repeated and does not qualify reboot persistence or other operating systems.
- Independent root confirmation, immutable pins, automatic rollback/fork rejection, bounded offline checkpoint proof transport, invalid-action-independent revocation learning, no provider ownership across prompts, and stale artifact publication rejection.
- Native prepare/drop/commit-failure tests ensure rejected policy/profile/project-wide reservation checks create no impossible pending barrier or published cache advance. Cached checkpoint checks retain the original verified policy without copying the entire history.
- Host trust tests cover protected owner/ancestor boundaries, exact pending recovery, immutable original receipts, completion-slot reservation, valid older-database restoration with redo, header-selection corruption, missing/corrupt/mismatched witness refusal, poisoned uncertain guards and subprocess termination at both host durability boundaries.
- Coordinated tests cover interrupted policy writes, original historical retries after later controls/domains, copied repository rollback, fresh-account observation of retained exact history, and preservation of competing revocations during failed recovery. Known conflicting policy remains remembered and its pending barrier is not force-cleared.
- Formatting and Clippy with warnings denied, including local Windows GNU all-target compilation/lint for the integrated workspace.
- Independent backup/restore, retained resources and branches, byte-identical re-export, and a save accepted concurrently with a pinned backup.
- Recomputed-checksum hostile archives, unsupported content, duplicate rows, missing dependencies, malformed branch names, and partial-output cleanup.
- Cross-checks of the portable core for WebAssembly and of the workspace for Android ARM64 and Windows GNU. These are compilation checks, not device/runtime qualification.

The [initial CI run](https://github.com/atsanna/gitb/actions/runs/39923421066) passed native Linux, Windows, and macOS formatting/lint/tests plus WebAssembly, Android ARM64, Windows GNU, FreeBSD, and iOS library checks for commit `5528f91`. The [maintenance CI run](https://github.com/atsanna/gitb/actions/runs/39926730096) also passed all five jobs for commit `a2ef66e`, including snapshot tests on all three native systems. The [portable identity CI run](https://github.com/atsanna/gitb/actions/runs/39929646822) passed all five jobs for `5ea3edc`. Later changes require their own verification. Platform-specific filesystem, credential, suspend/resume, and power-loss behavior still require qualification.

The [independent host-trust CI run](https://github.com/atsanna/gitb/actions/runs/39961401769) passed all six jobs for implementation commit `58ae0ad`: native Linux, Windows and macOS tests/lint, portable target checks, Apple library targets and Rust 1.90 minimum-version compilation. The Windows fixture inspects its abrupt-exit corruption image only after the child releases mandatory file locks. These filesystem/runtime checks do not execute additional native-vault entry operations or qualify physical power loss.

## Scale evidence

The [synthetic measurement report](benchmarks/local-store-2026-10-23.json) records 100k, 500k, and 1M opaque 16-byte records, initial load, twenty single-record edits per size, peak process memory, and apparent database file length. Each edit verifies the edited value and the retained initial value. The benchmark is reproducible with:

```sh
cargo run -p gitb-core --release --example local_scale -- 1000000
```

This measures the local repository's incremental costs. It does not qualify heterogeneous BIM geometry, editor integration, view calculation, full history growth, network replication, signatures, or concurrent collaboration. Numeric production budgets and reference hardware remain D-10 work.

The [maintenance measurement report](benchmarks/maintenance-2026-10-23.json) measures full graph inspection, backup, restore, and canonical re-export at the same three record counts, with eleven retained revisions. This is still synthetic storage evidence, not heterogeneous BIM or long-history product qualification.

The [authority journal measurement report](benchmarks/authority-journal-2026-10-23.json) records exact-edit preimage preparation, in-memory signing, individual durable proposal retention, a 1,000-action batch spanning 63 historical plus one current policy checkpoint, and complete storage/journal verification over 100k/500k/1M opaque model records. These are retained intent proposals; model heads remain unchanged and referenced payload closure is not admitted. Preparation and signing are outside retention timers. Peak memory includes initial model loading and native caches. The report preserves binary/source hashes and explicit qualification limits; its numbers do not qualify applied edits or network collaboration.

The historical [signed-realization measurement report](benchmarks/signed-realization-2026-10-23.json), measured before the independent host-trust integration, measures 100 actually applied signed single-record edits over 100k, 500k, 1M, and 10M initial opaque records on one final executable. Each input resupplies a shared 1 MiB blob/manifest graph; full resource revalidation and immediate durability remain inside realization timings. At 10M elements, median/p95 realization is 19.265/21.112 ms; full verification, backup including verification, and independent restore including verification take 284.083/299.228/330.466 seconds. The process peaks at 4,254,376 KiB resident memory across initial construction and all phases. It verifies 20,003,216 native CAS objects, 101 revisions, 100 realized descriptors, and two resources; source deletion precedes independent restore and all value/history/retry checks pass. Larger benchmark-only load/maintenance quotas are recorded explicitly; the fixed signed profile remains unchanged. One run per size, sixteen-byte values, a short signed history, and ordinary OS cache state do not qualify real BIM capacity. The [consolidated benchmark report](BENCHMARKS.md) provides all measured workloads, timing boundaries, resource/memory definitions, and reproduction details.

The [host-trust measurement report](benchmarks/host-trust-2026-10-23.json) separately measures coordinated signed edits, independent root/policy persistence and source-deleted model restoration over 100k and 10M opaque records. Its executable matches implementation commit `6ad3327`, preceding subsequent host path/ownership portability fixes. At 10M elements, its 100 coordinated realizations have median/p95 22.573/29.044 ms; verification, backup with verification and restore with verification take 291.618/302.766/335.073 seconds. Peak whole-process RSS is 4,254,992 KiB. The unchanged policy and uncontended account store do not measure revocation traffic, large policy histories or protected key providers. These are separate exploratory runs, not an isolated comparison of host-trust overhead.

## Acceptance evidence boundaries

| Requirement area | Current evidence | Remaining scope |
|---|---|---|
| AUT-01 through AUT-20, AUD-01/AUD-03 (partial foundation) | Signed attestations and typed intent, separate subject roles, exact confirmations, durable journal evidence/retries, transactional known-checkpoint guards, revocation-aware historical batches, atomic local signed-edit realization with retained declared payloads, and independently confirmed host roots/policy floors with exact interrupted-policy recovery. | Further native-provider and host-store platform qualification, root lifecycle, model-history/audit floors, organization identity federation, untrusted intake and importer evidence, shared admission/ordering, transport identity, and full audit/authentication qualification. Profile 4 implements project-wide key-role reservations and retained enrollment/replacement ceremonies; these do not qualify the complete authentication system. |
| DUR-05, AT-35 | Concurrent draft and authority updates are accepted while backups retain their pinned older views. | Future external pack retention, application materialization, and physical power-loss qualification. |
| DUR-06, AT-36 | Bounded regular-file parser; checksum, checkpoint, ordering and complete graph checks; staging before publication; hostile and truncated archives rejected. | Authenticated transfer, resumable/import workflows, and future profile data. |
| DUR-07, AT-45 | Restore after deleting the source test repository; historical resource and receipt retention; canonical re-export match. | Browser persistence, full application assets/adapters, recovery administration, and long-history/platform qualification. |
| DAT-05, SYN-03 | Full closure of the implemented local-profile snapshot, including history outside branch heads. | Verified remote synchronization boundaries, shared admission records, and closure of action kinds/payloads outside the implemented opaque-edit realization profile. |

No complete shared-collaboration acceptance scenario is certified by these local-profile checks.

A separate corruption probe remains a blocking model-storage qualification gap: after two acknowledged local-draft commits and process termination without cleanup, damaging the primary commit-slot checksum allowed the backend to reopen the preceding internally consistent revision. Ordinary content/hash verification cannot prove that such an older complete snapshot contains the last acknowledged model history. The independent host witness implemented here protects roots and policy floors; it does not yet anchor model revisions, all retained history or signed audit evidence. This case requires independently durable model/history anchoring and an explicit quarantine/recovery boundary before a stable native-storage claim. Automatic backend repair, an immediate commit or an internally valid older graph is not sufficient evidence of acknowledged-history preservation.

## Remaining implementation sequence

The next user-facing milestone is the [local BIMopen workflow](LOCAL-FIRST-DELIVERY.md). Advanced collaboration requirements remain in the specification; their implementation must follow a working local path rather than postpone it.

1. Deliver a qualified first BIMopen adapter on exported copies: explicit saved/recovered state, stable lineage identity mapping, complete supported metadata/resources, lossless bounded import/export, and content-based change detection.
2. Deliver local history/branches and element comparison, followed by conservative three-way integration with persistent conflicts. Keep document-wide settings, identity collisions and coupled references explicit. Supply comparison data for an editor overlay before claiming a completed editor integration.
3. Deliver bounded verified offline bundles for a shared folder/removable drive and a concrete one/two-user demonstration. Complete replicas and synchronization-versus-integration distinctions remain required.
4. Address release-blocking model/history rollback detection and uncertain-write recovery alongside this experimental workflow. Complete further power-loss, capacity, filesystem, portable persistence and materialization qualification before a stable-storage claim. Existing integrity checks and independent backups are a foundation, not closure of this gap.
5. Extend model-aware dependency validation, field-level merging, rebase provenance, staging, revert, workspaces and property history based on the first adapter's evidence.
6. Extend protected authentication/root lifecycle, organization identity, untrusted intake/importer evidence and shared audit/admission. Retain implemented signing/host-trust interfaces and optional unsigned local drafts; further authentication work must not block the local demonstration.
7. Add resumable encrypted network synchronization, local service/IPC, live following, and qualified 3/5-voter consensus with reserve promotion and permanent-majority-loss recovery after their open contracts are resolved.
8. Complete review/comments, immutable deliveries, publication/consumption, distributed jobs, native editor integration and the heterogeneous-model/platform/long-history/security/performance qualification matrix. Execute acceptance scenarios rather than inferring product readiness from synthetic storage results.

Profiles 2/3 retain their legacy domain-local binding semantics. Explicit profile 4 adds permanent project-wide key-role/subject/device reservations, rejecting conflicting retained histories during migration. Independent host roots and remembered policy checkpoints are implemented as a separate local integration. Organization-wide identity, root rotation/disaster recovery, shared latest-policy ordering, and complete model/audit anchoring remain open AUT/AUD work; domain signatures, account-state persistence and software-key storage do not establish these properties.

The four C ambiguities and ten D contracts remain tracked in [Open questions](OPEN-QUESTIONS.md). The experimental [local draft profile](LOCAL-STORE-PROFILE.md) specifies only a subset of local foundations and must not silently become a public shared protocol.
