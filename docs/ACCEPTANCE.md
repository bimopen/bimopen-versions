<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Acceptance and qualification scenarios

Status: full acceptance suite pending. Initial local-storage tests provide partial evidence described in [Implementation status](IMPLEMENTATION.md); no complete scenario is certified by this document. Stable AT and T-R identifiers are retained from the original requirements and collaboration workflow review. Each implementation result must record corpus, software versions, configuration, hardware, observed outcomes, and retained evidence. A scenario description is not a passed test.

## Baseline scenarios

| ID | Scenario | Required observable outcome |
|---|---|---|
| AT-01 | Two users change independent objects on an open branch | Both transactions are retained and converge without duplication. |
| AT-02 | Two users change the same wall axis | No silent overwrite; a conflict or an explicitly verified integration rule. |
| AT-03 | Wall deletion versus a newly inserted hosted window | Detect the host/opening dependency conflict. |
| AT-04 | Lose the leader while quorum remains available | Safe election and continuity without incompatible confirmed histories in the same authority domain. |
| AT-05 | Lose a voter and promote a reserve | Safe membership transition, caught-up state, and no reuse of the failed node's identity. |
| AT-06 | Only one voter and two workers remain | Live autonomous-branch work, local saving, and delivery remain possible; no false confirmation by the original quorum. |
| AT-07 | One isolated workstation | Modeling, local revisions, and document production work without a remote service. |
| AT-08 | Two partitions work and reconnect | Preserve both histories; separate content synchronization from integration. |
| AT-09 | Rebase onto an advanced branch with conflicts | Guided resolution, recoverable old revisions, and recorded source provenance. |
| AT-10 | Rebase work that has already been delivered | The earlier delivery remains immutable and reconstructible. |
| AT-11 | Broken network card, USB transfer | Import as a branch and merge on the destination machine. |
| AT-12 | Import the same bundle twice | No duplicate application. |
| AT-13 | Move the project folder to another path or machine | Operate without the original path and without inheriting the original user's private identity. |
| AT-14 | Crash after persistence but before client acknowledgment | Retry loses or duplicates no durable transaction. |
| AT-15 | Compare branches containing equal and different elements | Overlay only differences while preserving active work. |
| AT-16 | Equal geometry with different properties | Inspect the difference without false equivalence. |
| AT-17 | Worker fails or returns an obsolete result | Reassign or discard; do not publish stale output as current. |
| AT-18 | Complete replica after synchronization | Verify locally all required retained shared revisions and resource closure through the synchronization point. |
| AT-19 | Compaction and logical branch deletion | No loss of required historical revisions. |
| AT-20 | Real models of 100k, 500k, and 1M objects | Measure end-to-end workloads on declared hardware; object count alone does not qualify capacity. |
| AT-21 | Event claims a person's name with a key not attested for that person | Do not report verified authorship for that person. |
| AT-22 | Known workstation, different logged-in user | Use the actual user's signature and permissions. |
| AT-23 | One person uses two devices | Common UserId with separately revocable credentials. |
| AT-24 | Copy repository or USB bundle to another machine | Preserve permitted data access without automatically copying private keys. |
| AT-25 | Replay across projects, domains, or action types | Reject use in the wrong context. |
| AT-26 | User changes their own role in an autonomous branch | No escalation in the original authority's control plane. |
| AT-27 | Credential revoked while the workstation is offline | Preserve local work; reevaluate admission without trusting claimed local time. |
| AT-28 | Event already admitted before revocation | Preserve historical admission evidence and distinguish it from new proposals. |
| AT-29 | Account recovery and key rotation | Attest the new credential, preserve old signatures, and retain recovery history. |
| AT-30 | Candidate changes after approval | Do not reuse an approval for changed relevant inputs. |
| AT-31 | Rebase changes originally signed data | New reapplicator signature with a verifiable link to the original. |
| AT-32 | Importer resolves a conflict | Distinguish resolution author, original author, and importing actor. |
| AT-33 | Crash between repository, resource/root, and working-file updates | Recover a state consistent with acknowledgments already issued. |
| AT-34 | Leader dies before blobs reach the required durable quorum | No confirmed revision whose required contents cannot meet the promised recovery guarantee. |
| AT-35 | USB export during compaction | Pin a coherent export snapshot; do not declare an arbitrary live directory copy valid without verification. |
| AT-36 | Truncated, oversized, cyclic, or path-hostile bundle | Bound staging, prevent path escape and resource exhaustion, and avoid partial application. |
| AT-37 | Audit tail removed or an old checkpoint replayed | Detect rollback relative to known anchors; do not claim certainty about states never received. |
| AT-38 | Cloned node or credential | A duplicate identity is not an independent voter; no unauthorized automatic promotion. |
| AT-39 | Worker gives incorrect quantities with correct input hashes | Input identity alone is not proof of correct computation; enforce the configured verification policy. |
| AT-40 | Session or credential becomes unavailable during work | Preserve drafts without fabricating a signature or approval. |
| AT-41 | One small edit in a one-million-element model | Measure manifest, hashing, and signing cost; expose and justify any whole-model scan. |
| AT-42 | Slow replica and large initial transfer | Bounded memory and queues; responsive control and local modeling. |
| AT-43 | Disk approaches capacity as history grows | No silent deletion of retained history or false complete-replica state; explicit capacity diagnostics. |
| AT-44 | Large identifiers and numeric limits across platforms | Matching canonical bytes and signature verification without identifier precision loss. |
| AT-45 | Restore independent backup and qualify a browser replica | Verify closure and actual durable storage; RAM alone is not persistence. |

## Additional workflow scenarios

| ID | Scenario and expected behavior |
|---|---|
| T-R01 | Two designers work in one area: early contention warning, no lost work, and a coherent conflict if both continue. |
| T-R02 | Reservation, partition, and expiry: retain autonomous work and do not invent retroactive exclusivity on return. |
| T-R03 | A structural revision is published: the MEP team stays pinned to its consumed revision until choosing to update. |
| T-R04 | Coordinate or unit change: reproduce the same federation on two machines and in offline delivery. |
| T-R05 | Valid record merge creates a geometric clash: report the coordination check and decision separately from merge success. |
| T-R06 | One voter and two workers: autonomous local collaboration and export remain available without false official confirmation. |
| T-R07 | Two groups are partitioned for days: recover both histories and integrate with explicit dependencies. |
| T-R08 | USB bundle includes drafts and assets: transfer no private user keys; distinguish original author and importer. |
| T-R09 | Large live-edit bursts: retain history while coalescing derived work and bounding queues. |
| T-R10 | 100k/500k/1M models: measure work-area load/unload, simple and complex geometry, many constraints, and rooms. |
| T-R11 | Long history and many assets: measure clone, property-history lookup, recovery, and disk growth. |
| T-R12 | Older client release: negotiate capabilities explicitly and never silently drop unknown fields on save. |
| T-R13 | Administrator revokes permissions while a colleague is offline: preserve the draft, reevaluate admission, and audit correctly. |
| T-R14 | Independent backup restore: verify data, resources, references, and proof closure. |

## Qualification discipline

Prototype checks must additionally exercise writer ownership between editor and CLI, interrupted IPC operations, API/schema compatibility, authority bootstrap, and permanent-quorum-loss recovery once their contracts are defined. Those open contracts cannot be declared tested merely by passing another scenario.

Separate interactive latency, local durability, shared admission, synchronization catch-up, geometry regeneration, visual comparison, import/export, clone, and restore. Include concurrent users, slow or failing peers, long histories, large textures/resources, and disk pressure. Record distributions and budgets on representative hardware rather than reporting only an average or an isolated object count.

A full local replica is not an independent backup against accidental deletion or corruption replicated to peers. Recovery tests must include separately retained backups and known audit checkpoints. A successful data merge is not a passed geometric or disciplinary coordination check.

See [Specification](SPECIFICATION.md), [Open questions](OPEN-QUESTIONS.md), and [Design supplements](DESIGN-NOTES.md).
