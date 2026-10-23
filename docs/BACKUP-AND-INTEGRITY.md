<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Integrity inspection and independent backups

Status: implemented for experimental local draft profile 1 and authority journal profile 2. This provides an independent recoverable copy of that profile; it is not the authenticated synchronization, shared admission, or semantic merge protocol.

## Commands

```sh
gitb verify project-repository
gitb backup project-repository project.backup
gitb restore project.backup restored-repository
```

The backup command reports a `snapshot` identifier. Keep that identifier separately when a known checkpoint is required, then supply it through `--expected-snapshot` on restore. A checksum in the same file detects accidental damage but does not authenticate the person who created it or prevent an attacker from replacing the entire file with another valid snapshot.

The library exposes `Repository::verify`, `write_backup`, `export_backup`, and `restore_backup`. Restore accepts an optional expected snapshot and returns the new repository and its verified report. A stream caller owns output flushing and persistence; file export flushes, syncs, and publishes a new file without replacing an existing file.

## Inspection scope

Inspection pins one database read view and checks:

- The supported repository version, exact authoritative table set, and project metadata. Unknown tables are rejected instead of silently omitted from a backup.
- Every retained object's identity, hash, kind, canonical encoding, and dependencies, including historical content outside current branch roots.
- Tree search ordering over full descendant ranges, deterministic heap priorities, value kinds, and bounded height.
- Revision project identity, parent and model-root kinds, and the complete retained dependency closure.
- Branch names and heads, transaction receipts, and their reverse correspondence to revision transaction IDs and request fingerprints.
- In profile 2, canonical authority declarations/controls/proposals, control signatures, historical action signatures and checkpoint chronology, with no implicit trust in restored roots.

Disk-backed verification summaries avoid rehashing a shared immutable subtree for every historical root. Each scratch database cache is configured to 16 MiB; profile 2 can retain both native-tree and journal scratch databases concurrently, for up to 32 MiB of configured scratch caches, in addition to policy state and native repository memory. Traversal uses an explicit bounded work stack rather than recursively following an unbounded revision chain. Scratch summaries are disposable and are never authoritative project data. The native database's own cache and source-model loading have separate memory costs.

This validates the implemented storage structure and opaque values. It does not validate building geometry, design constraints, externally trusted enrollment, complete payloads referenced only by signed action hashes, or knowledge of unseen shared updates. Journal signatures are checked relative to declared roots; this is not independent trust or shared admission. It cannot prove a locally valid snapshot is newer than a checkpoint that was never received.

## Snapshot consistency and retention

A backup contains all authoritative tables of the local profile: project identity, every retained immutable object, branch heads, transaction receipts, and, in profile 2, all three public authority journal tables. Earlier blobs remain included even when deleted from the current model. Unchanged content is deduplicated by object identity. The read transaction remains pinned through verification and serialization, so concurrent saves cannot mix old and new states into one backup.

Only authoritative database content is serialized. Adjacent operating-system files, caches, session credentials, and unrelated files are not copied. Future authoritative tables must be incorporated by a declared profile upgrade; the current exporter refuses an unknown table set.

A backup clones all locally retained branches and drafts known to that repository. This differs from publishing selected work to collaborators. Restoring creates a new repository; importing changes into an existing branch and preserving importer provenance are separate work still to implement.

## Staging and publication

Restore reads a regular file, applies byte/count/allocation/deadline limits, verifies canonical ordering and per-object hashes, and checks the final checksum and optional expected checkpoint. It then verifies the complete restored graph in a private staging repository.

The destination parent must be a trusted local directory. An existing destination is never overwritten. Only after verification does restore reserve a new destination directory and rename the closed, fully written database into it on the same filesystem. On Unix, new directory entries are synced. Platform-specific power-loss qualification remains pending as described in [Portability](PORTABILITY.md).

A crash before publication may leave an unpublished staging directory or an empty reserved destination; neither is accepted as a usable repository. A crash or directory-sync error after publication may leave a complete repository even if the caller received no successful result. This is an uncertain outcome, rather than evidence that the destination is absent. Inspect that repository rather than overwriting it. Original backups remain unchanged, and a retry to a fresh destination remains possible. Automatic recovery/cleanup of interrupted staging directories remains future work; never delete a staging area merely because another process's operation appears slow.

## Resource controls

The CLI exposes `--max-bytes`, `--max-objects`, `--max-branches`, `--max-transactions`, `--max-object-bytes`, `--max-pending-work`, and `--max-seconds`. Defaults are 4 GiB, 10 million objects, 100,000 branches, 2 million transactions, 16 MiB plus an object header per object, 100,000 pending traversal items, and 600 seconds. Larger valid projects need explicit budgets, not silent omission.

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
