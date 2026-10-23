<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Integrity inspection and independent backups

Status: implemented for the experimental local draft profile. This provides an independent recoverable copy of that profile; it is not the authenticated synchronization, shared admission, or semantic merge protocol.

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

Disk-backed verification summaries avoid rehashing a shared immutable subtree for every historical root. The scratch cache is capped at 16 MiB; traversal uses an explicit bounded work stack rather than recursively following an unbounded revision chain. Scratch summaries are disposable and are never authoritative project data. The native database's own cache and source-model loading have separate memory costs.

This validates the implemented storage structure and opaque values. It does not validate building geometry, design constraints, user enrollment, signatures, authorization, or knowledge of unseen shared updates. It cannot prove a locally valid snapshot is newer than a checkpoint that was never received.

## Snapshot consistency and retention

A backup contains all authoritative tables of the local profile: project identity, every retained immutable object, branch heads, and transaction receipts. Earlier blobs remain included even when deleted from the current model. Unchanged content is deduplicated by object identity. The read transaction remains pinned through verification and serialization, so concurrent saves cannot mix old and new states into one backup.

Only authoritative database content is serialized. Adjacent operating-system files, caches, session credentials, and unrelated files are not copied. Future authoritative tables must be incorporated by a declared profile upgrade; the current exporter refuses an unknown table set.

A backup clones all locally retained branches and drafts known to that repository. This differs from publishing selected work to collaborators. Restoring creates a new repository; importing changes into an existing branch and preserving importer provenance are separate work still to implement.

## Staging and publication

Restore reads a regular file, applies byte/count/allocation/deadline limits, verifies canonical ordering and per-object hashes, and checks the final checksum and optional expected checkpoint. It then verifies the complete restored graph in a private staging repository.

The destination parent must be a trusted local directory. An existing destination is never overwritten. Only after verification does restore reserve a new destination directory and rename the closed, fully written database into it on the same filesystem. On Unix, new directory entries are synced. Platform-specific power-loss qualification remains pending as described in [Portability](PORTABILITY.md).

A crash before publication may leave an unpublished staging directory or an empty reserved destination; neither is accepted as a usable repository. A crash after publication may leave a complete repository even if the caller did not receive the result. Inspect that repository rather than overwriting it. Original backups remain unchanged, and a retry to a fresh destination remains possible. Automatic recovery/cleanup of interrupted staging directories remains future work; never delete a staging area merely because another process's operation appears slow.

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
