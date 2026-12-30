<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Integrity inspection and independent backups

Status: implemented for experimental local draft profile 1, authority journal profile 2, signed local-realization profile 3, and credential-lifecycle profile 4. This provides an independent recoverable copy of each implemented profile; it is not the authenticated synchronization, shared admission, or semantic merge protocol.

The explicit [DAG capability family v5](MERGE-DAG.md) preserves each base profile's exact table inventory while allowing kind-3 merge revisions. V5 canonical backups add a base-role tag; old v1–v4 archive bytes remain unchanged. Inspection follows all model parents and rejects merge objects in a repository or archive that lacks the capability. Signed realization still records its own linear signed-Edit result; reading an earlier merge base does not create signed-merge authority.

## Commands

```sh
bimv verify project-repository
bimv verify project-repository --revision "$REVISION"
bimv backup project-repository project.backup
bimv restore project.backup restored-repository
```

The backup command reports a `snapshot` identifier. Keep that identifier separately when a known checkpoint is required, then supply it through `--expected-snapshot` on restore. A checksum in the same file detects accidental damage but does not authenticate the person who created it or prevent an attacker from replacing the entire file with another valid snapshot.

The library exposes `Repository::verify`, `write_backup`, `export_backup`, and `restore_backup`. Restore accepts an optional expected snapshot and returns the new repository and its verified report. A stream caller owns output flushing and persistence; file export flushes, syncs, and publishes a new file without replacing an existing file.

### Inspect one retained revision

Use `verify --revision` on a LocalDraft replica to check the native model
and all ancestors of one immutable revision ID. The command checks
canonical objects and matching transaction receipts in a pinned read
and returns `scope: revision_closure` with that exact revision. An
unavailable revision fails the check. The check leaves branch heads
in place and applies the ordinary maintenance budgets to the selected
closure. The Rust API is `Repository::verify_revision`.

This is a local integrity observation. It does not check unrelated
references, validate format semantics, certify that the content will
remain pinned, or provide an admission or durability receipt for a quorum.
The default `verify` command still inspects the full repository.

## Inspection scope

Inspection pins one database read view and checks:

- The supported repository version, exact authoritative table set, and project metadata. Unknown tables are rejected instead of silently omitted from a backup.
- Every retained object's identity, hash, kind, canonical encoding, and dependencies, including historical content outside current branch roots.
- Tree search ordering over full descendant ranges, deterministic heap priorities, value kinds, and bounded height.
- Revision project identity, every parent and model-root kind, and the complete retained dependency closure; merge parents are never silently reduced to the first parent.
- Branch names and heads, transaction receipts, and their reverse correspondence to revision transaction IDs and request fingerprints.
- In profiles 2, 3 and 4, canonical authority declarations/controls/proposals, control signatures, historical action signatures and checkpoint chronology, with no implicit trust in restored roots.
- In profile 4, signed proof-mode activation for every domain, exact permanent project-wide credential reservations, domain-scoped challenge receipts, and the enrolled device requirement at post-activation first-realization checkpoints.
- In profiles 3 and 4, stable branch/domain bindings, normalized descriptor identities, typed resource hashes/graphs, exact signed edit commitments, actual base reads, deterministic model transitions, reverse transaction indexes, and historical first-realization eligibility.

Disk-backed verification summaries avoid rehashing a shared immutable subtree for every historical root. Each stage configures its scratch database cache to 16 MiB. Native-tree summaries are released before realization verification; that stage returns before authority verification allocates its scratch state. These sequential scratch-cache budgets are not an overall process-memory cap: native repository caches, policy snapshots, resource metadata, parsed inputs, and bounded transition overlays have separate costs. Traversal uses an explicit bounded work stack rather than recursively following an unbounded revision chain. Scratch summaries are disposable and are never authoritative project data. Resource hashes/typed closure metadata are reused across retained descriptors rather than hashing a shared body for every edit.

This validates the implemented storage structure and opaque values. It does not validate building geometry, design constraints, externally trusted enrollment, complete payloads referenced only by signed action hashes, or knowledge of unseen shared updates. Journal signatures are checked relative to declared roots; this is not independent trust or shared admission. It cannot prove a locally valid snapshot is newer than a checkpoint that was never received.

Native revision-parent inspection has an independent `--max-revision-edges` allowance (default 16,000,000), separate from object counts, work-stack and byte limits. Additional edges are charged even when their ancestors share immutable content.

## Snapshot consistency and retention

A backup contains all authoritative tables of the local profile: project identity, every retained immutable object, branch heads, transaction receipts, the three public authority journal tables in profiles 2/3/4, all five additional realization tables in profiles 3/4, and both public credential-index tables in profile 4. Earlier blobs remain included even when deleted from the current model. Unchanged content is deduplicated by object identity. The read transaction remains pinned through verification and serialization, so concurrent saves cannot mix old and new states into one backup.

Only authoritative database content is serialized. Adjacent operating-system files, caches, session credentials, and unrelated files are not copied. Future authoritative tables must be incorporated by a declared profile upgrade; the current exporter refuses an unknown table set.

A backup clones all locally retained branches and drafts known to that repository. This differs from publishing selected work to collaborators. Restoring creates a new repository. The separate [offline exchange](OFFLINE-EXCHANGE.md) joins bounded complete local-draft history and names received observations without moving local model heads; it is not automatic branch integration.

## Staging and publication

Restore reads a regular file, applies byte/count/allocation/deadline limits, verifies canonical ordering and per-object hashes, and checks the final checksum and optional expected checkpoint. It then verifies the complete restored graph in a private staging repository. Native staging directories are created with Unix mode `0700` before writing model data. Windows callers must provide account-private temporary and destination-parent locations; that precondition is separate from the trust store's ACL adapter and target runtime qualification.

The destination parent must be a trusted local directory. An existing destination is never overwritten. Only after verification does restore reserve a new destination directory and publish the closed, complete protected container on the same filesystem. Independent guard files arrive before the database, which is the final visible component. Restore generates a new physical replica identity and fresh retained initialization/restore deltas; physical source floors and witness files are not cloned by the logical archive. On Unix, new directory entries are synced. Platform-specific power-loss qualification remains pending as described in [Portability](PORTABILITY.md).

A crash before publication may leave an unpublished staging directory or an empty reserved destination; neither is accepted as a usable repository. A crash or directory-sync error after publication may leave a complete repository even if the caller received no successful result. This is an uncertain outcome, rather than evidence that the destination is absent. Inspect that repository rather than overwriting it. Original backups remain unchanged, and a retry to a fresh destination remains possible. Automatic recovery/cleanup of interrupted staging directories remains future work; never delete a staging area merely because another process's operation appears slow.

For a quarantined protected source with a surviving completed floor and complete retained redo, `bimv storage recover SOURCE NEW_DESTINATION` reconstructs the captured acknowledged history without mutably opening the original database. It fully verifies that history and publishes a new protected replica plus source-bound recovery report. This completed-history command refuses missing/corrupt evidence and does not select a merely prepared intention. Prepared storage has a separate `storage inspect-pending` / `storage recover-pending` workflow: full prior/proposed verification, exact source-bound confirmation, mandatory independent account-store checks, and new-destination publication only. Unavailable native data can be reconstructed from complete retained evidence. A valid older ancestor additionally requires exact retained-floor membership, preimage-checked suffix replay and full proposal-snapshot equality; unrelated or mixed readable states are refused. Existing nonzero policy floors and exact host pending records cannot be omitted or replaced. The original remains unchanged and quarantined. These workflows are separate from restoring an independently supplied archive; see [model/history durability](MODEL-HISTORY-DURABILITY.md).

## Resource controls

The CLI exposes `--max-bytes`, `--max-objects`, `--max-branches`, `--max-transactions`, `--max-object-bytes`, `--max-resource-bytes`, `--max-descriptor-bytes`, `--max-scratch-bytes`, `--max-pending-work`, `--max-shape-reads`, and `--max-seconds`. Defaults are 4 GiB total, 10 million object records, 100,000 branch records, 2 million transaction rows, 16 MiB plus four bytes per model object, 16 MiB plus 128 bytes per typed resource, 32 MiB per descriptor, 64 MiB of generated keys and canonical object bytes per realization-verification overlay, 100,000 pending traversal items, 32,000,000 additional tree-shape node fetch attempts per signed-history realization pass, and 600 seconds. Native, authority, and realization tables share aggregate count/byte budgets; table-specific counts do not each receive a fresh full allowance. Larger valid projects need explicit budgets, not silent omission.

Completed and prepared storage recovery additionally expose `--max-floors` (10,000) and `--max-redo-bytes` (8 GiB). Prepared inspection/recovery adds `--max-database-bytes` (8 GiB) for the physical native copy. Its history-work allowance charges the reconstructed prior chain once, the proposed transition and any verified ancestor-suffix replay; physical snapshot copying and maintenance snapshot inspections have separate bounds. Cooperative preparation, publication-staging and source-revalidation phases have separate duration checks, not one hard wall-clock timeout.

`max_scratch_bytes` is independent of the aggregate authoritative `max_bytes` quota. It bounds generated key plus canonical object bytes in each temporary model-transition overlay, not retained repository data or all process memory. A valid repository at its exact authoritative byte allowance must not fail merely because deterministic verification also needs scratch space. Allocator/map overhead, fetched values, descriptor decoding, policy state, and the sequential 16 MiB scratch database caches remain separate. `max_pending_work` also bounds the number of overlay entries; this does not turn the scratch-byte quota into a total RSS cap.

The shared maintenance flag `--verification-cache-mib` configures the
cache for the temporary summary index used by full and selected native
verification. The default is 16 MiB and accepted values are 16 through
256 MiB. It changes neither verification coverage nor the logical replay,
deadline and object limits. This is a cache capacity setting, not a
limit on total memory or temporary disk usage. The
[cache sizing benchmark](BENCHMARKS.md#verification-summary-cache-sizing-at-one-million-records)
measured the tradeoff on Linux.

`MaintenanceLimits::max_shape_reads` is shared across the complete signed-history realization loop, not reset per descriptor or change. It counts repeated additional structural fetch attempts needed to prove final depths after promotions and two-child joins, excluding ordinary edit paths and value payload reads. The same `--max-shape-reads` argument is available to recovery and exchange commands that use shared maintenance limits. Separate snapshot inspections own separate history-pass allowances. This configurable inspection budget does not change the fixed 32,000,000 allowance for a native write or exact single-request replay, the depth-256 invariant, `max_scratch_bytes`, authoritative byte/count limits or deadlines. It is not a total I/O, RSS or elapsed-time cap. See [tree edit limits](TREE-EDIT-LIMITS.md) for the valid-baseline assumption and possible full-subtree work.

Deadlines are cooperative checks between operations, not cancellation of a blocked kernel call. The format uses no compression, archive paths, symbolic links, or executable hooks. Lengths and counts are checked before allocating or inserting records; duplicate or unordered records are rejected. No part of a failed archive is published to an existing project.

## Canonical backup profile v1

All integers are unsigned 64-bit big-endian. IDs are raw fixed-width bytes, not text.

| Section | Encoding |
|---|---|
| Header | Eight bytes `47 42 42 41 43 4b 01 00`, 16-byte project ID, object count, branch count, transaction count. |
| Objects | Strictly increasing 32-byte object IDs; each followed by byte length and canonical object bytes. |
| Branches | Strictly increasing names; each encoded as byte length, ASCII name, and head tag 0 or tag 1 followed by a 32-byte revision ID. |
| Transactions | Strictly increasing 16-byte transaction IDs; each followed by 32-byte request fingerprint and 32-byte revision ID. |
| Trailer | SHA-256 of all preceding bytes. No trailing data is accepted. |

The snapshot ID is the trailer digest. Identical logical repositories produce identical backup bytes independent of database page layout and folder location. This profile is deliberately versioned separately from any future network protocol or signed event envelope.

See [Implementation status](IMPLEMENTATION.md) for evidence and [maintenance measurements](benchmarks/maintenance-2026-10-23.json) for the declared synthetic workload.

## Canonical backup profile v2

Profile 2 uses header bytes `47 42 42 41 43 4b 02 00`. After project ID and the three profile-1 counts it adds authority-anchor, control, and retained-action counts. The original objects/branches/transactions sections remain unchanged. Three further sections serialize `authority_anchors`, `authority_controls`, and `authority_actions` in that order. Each row contains key length, key bytes, value length, and exact stored value bytes; rows are strictly increasing by key. Key lengths are exactly 16, 24, and 32 bytes respectively. Anchor values are 32 bytes; control and action allocations are additionally capped to their 4 KiB and 64 KiB stored-record limits before reading.

The same SHA-256 trailer covers the complete body. Combined counts and bytes share maintenance budgets with native model content. Restoration creates all journal tables and the new repository marker in staging, then verifies historical signatures and checkpoint chronology before publication. It does not establish that a stored declaration is trusted by the receiving user or that referenced action payloads are available. See [authority journal](AUTHORITY-JOURNAL.md).


## Canonical backup profile v3

Profile 3 uses header bytes `47 42 42 41 43 4b 03 00`. Its header includes the three native counts, three authority counts, and five further counts for branch identities, descriptors, resources, realizations, and reverse transaction bindings. The native and authority sections preserve their existing encodings. The additional sections occur in this order:

| Section | Key | Stored value |
|---|---|---|
| `branch_identities` | Length-prefixed portable name | Length-prefixed 32-byte branch/domain binding |
| `edit_descriptors` | Length-prefixed 32-byte descriptor ID | Length-prefixed normalized canonical JSON |
| `edit_resources` | Length-prefixed 32-byte resource ID | Length-prefixed typed canonical resource bytes |
| `edit_realizations` | Length-prefixed 32-byte domain/action key | Length-prefixed canonical local realization record |
| `realization_transactions` | Length-prefixed 16-byte transaction ID | Length-prefixed 32-byte domain/action binding |

Rows are strictly increasing by key. Resource and descriptor allocations respect their separate configured limits and structural caps; realization records are capped to 4 KiB, and reverse bindings must be exactly 32 bytes. Combined counts use checked arithmetic before staging allocations. The SHA-256 trailer covers all sections, and no trailing bytes are accepted. Profile-1 and profile-2 backup encodings remain unchanged.

The pinned snapshot retains all twelve authoritative tables, including old resources and realization evidence outside current heads. Restore constructs the declared complete profile in staging and validates descriptors, resource closure, exact signed intent, deterministic model results, historical policy eligibility, and receipt/index relationships before publication. Unrelated journal proposals can still reference payloads that have never been supplied; these are not converted into complete model data by backup.

Source-deletion restore/re-export, hostile reverse-link changes with recomputed archive checksums, concurrent signed updates during pinned backup, and per-kind restore budgets have dedicated integration coverage. See [signed realization](SIGNED-REALIZATION.md) for the implemented local scope. Independently pinned roots, remembered policy checkpoints, and known snapshot IDs remain caller trust inputs; restoring a declaration does not establish authenticated enrollment or global freshness.


## Canonical backup profile v4

Profile 4 uses header bytes `47 42 42 41 43 4b 04 00`. Its header extends the eleven profile-3 counts with project-credential and consumed-challenge counts. All profile-3 sections remain unchanged, followed by `project_credentials` and `enrollment_challenges` in that order. Both sections use length-prefixed 32-byte keys and length-prefixed values in strictly increasing key order. Credential values are canonical public JSON capped to 512 bytes and the configured individual-record allowance. Challenge receipt values must be exactly 32 bytes. Credential rows consume the combined object allowance; challenge receipts consume the combined transaction allowance. All rows consume the shared authoritative-byte budget.

The exporter pins all fourteen authoritative tables through verification and serialization. Restore constructs the exact profile in staging and independently rebuilds credential indexes from verified retained control chains. A checksum-correct changed credential/device binding, repointed challenge receipt, missing activation, post-activation legacy enrollment, or attempted downgrade that preserves new controls fails before destination publication. Successful old realizations retain their original pre-activation meaning. Backup contains no provider secrets or account-local key handles. Profile-1/2/3 byte encodings remain unchanged. See [credential lifecycle](CREDENTIAL-LIFECYCLE.md).
