<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Experimental local draft profile v1

This document specifies the original draft object and request encodings, which remain unchanged in the later native profiles. The [authority journal](AUTHORITY-JOURNAL.md) , [signed local realization](SIGNED-REALIZATION.md), and [credential lifecycle](CREDENTIAL-LIFECYCLE.md) add explicitly versioned tables and behavior. This draft encoding is not the finalized shared event, signature, admission, or network protocol and does not resolve the open identity and authority contracts. Compatibility changes require a new explicit profile; signed public protocols must not be inferred from this draft format.

The explicit [DAG extension](MERGE-DAG.md) adds a separate kind-3/profile-2 revision and merge-request domain under native capability family v5. It does not alter the kind-2/v1 encoding specified here. Existing linear APIs reject a kind-3 result; envelope/graph APIs expose every parent. Base repository roles and graph capability are separate declarations.

## Canonical content

Every immutable object begins with bytes `47 42 01` followed by a one-byte kind. IDs are SHA-256 over all object bytes, represented by exactly 64 lowercase hexadecimal digits. Project, transaction, and element IDs contain 16 raw bytes and use exactly 32 lowercase hexadecimal digits in JSON. They never pass through floating-point numbers.

- Kind 0: blob; the remaining bytes are the exact opaque value. Present empty bytes differ from an absent element.
- Kind 1: tree node; 16-byte element ID, 32-byte blob ID, optional left node, optional right node. An optional ID is tag 0 for absence or tag 1 followed by 32 bytes. Reject other tags and trailing bytes.
- Kind 2: local revision; 16-byte project ID, 16-byte transaction ID, optional parent revision, optional model root, 32-byte request fingerprint, then a UTF-8 message prefixed by its unsigned 64-bit big-endian byte length (maximum 4096 bytes).

Trees are deterministic persistent treaps ordered by element ID. Node priority is SHA-256 of `bimv/treap-priority/v1` followed by one NUL byte and the raw element ID; ties use element ID. The smaller tuple is above the larger tuple. Bound traversal depth to 256. Reject excessive depth rather than overflowing the stack or losing previous state.

Initial bulk construction writes final nodes once; an ordinary update copies only affected paths. Immutable prior roots and content are retained. Expected logarithmic behavior follows the hash priorities; this is not a proof of a worst-case logarithmic bound against adversarially chosen keys.

## Request identity

The fingerprint starts with `bimv/local-draft-request/v1` and one NUL byte, then project ID, transaction ID, length-prefixed branch UTF-8 bytes, optional expected head, length-prefixed message, unsigned 64-bit change count, and changes sorted by element ID. Each change contains element ID, optional expected blob ID, and tag 0 for deletion or tag 1 followed by length-prefixed replacement bytes. All variable byte lengths and counts are unsigned 64-bit big-endian integers. Duplicate element IDs are rejected.

Transaction IDs are scoped to a project and must be independently collision-resistant in future offline editing clients. This initial low-level API accepts caller-supplied IDs. An identical retry returns the original receipt even if the branch has since advanced. Reusing an ID for changed content fails. No timestamp decides conflict resolution.

## Atomicity and durability

One native database transaction contains new blobs, new immutable nodes, the revision, branch-reference movement, and the request-to-receipt index. All change preconditions are checked against the original root before any replacement is applied. A stale expected head or failed element precondition aborts publication. Initial repository creation refuses an existing path.

The backend requests [`redb::Durability::Immediate`](https://docs.rs/redb/4.3.0/redb/enum.Durability.html). New repositories also use the versioned [independent storage floor](MODEL-HISTORY-DURABILITY.md): retained redo and a prepared witness precede an immediate two-phase native commit, and the local receipt follows independently completed-floor publication. The physical `metadata.storage` row is local to that envelope; immutable logical encodings and canonical backups remain unchanged. Legacy repositories are logically read-only and can be migrated through verified backup/restore into a new protected replica. See the backend's [transaction API](https://docs.rs/redb/4.3.0/redb/struct.WriteTransaction.html). Content hashes use the [RustCrypto SHA-2 implementation](https://docs.rs/sha2/0.10.9/sha2/).

Objects are packed into database tables rather than mapped to one filesystem file per element. Point reads verify object hashes. The database enforces one open native owner; its in-process write transactions serialize reference movement. Multi-process service delegation is future work. This layer does not yet include a working-file materializer, native format adapter, or integrity-repair command. [Full inspection and snapshot backup/restore](BACKUP-AND-INTEGRITY.md) are implemented for the current local profile; inspection detects damage without rewriting source data.

## Limits and attribution

Default API limits are 10,000 changes, 1 MiB per value, 16 MiB total replacement bytes, and a 4096-byte message. A caller may set declared limits within the profile's message maximum. The draft commit command additionally bounds its input JSON file to 32 MiB. Signed realization uses its own fixed limits and input bound, described in its profile. This is not the qualified streaming parser required for untrusted network/USB imports.

Every unsigned draft receipt states `local-durable` and `unattributed-draft`, including unsigned drafts created in a later native profile. No supplied display name, local path, project ID, or node address is treated as verified human identity. Enrollment, cryptographic action signatures, authorization, revocation, shared quorum, and protected integration are not implemented by this profile.

The backend is selected for an initial measurable implementation, not a claim that every future shared storage contract is closed. No garbage collection is implemented; historical content must not be silently removed.
