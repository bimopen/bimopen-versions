# Paired native replica inventory differences

SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
SPDX-License-Identifier: AGPL-3.0-or-later

`PinnedReplicaInventoryDifference` provides bounded read-only observations between two actual verified native inventory pins. It does not authorize object admission, semantic merge, reference updates, deletion, transaction replay or participant identity.

The [local comparison CLI](PAIRED-INVENTORY-CLI.md) exposes this owner through `bimv exchange diff SOURCE TARGET`, with bounded redacted output and explicit prefix truncation. It does not serialize private cursors or avoid complete cold-opening costs.

## Construction and ownership

Construct both pins with `Repository::replica_inventory`, then move them into `PinnedReplicaInventoryDifference::new(source, target, limits)`. Both pins must be healthy and have the same project and exact captured LocalDraft capabilities. Linear, merge-DAG and reference-event profiles are individually supported, but mixing their profiles is refused. Different protected replica labels are allowed. No caller-built summary, descriptor or checkpoint can substitute for a pin.

Both inventories retain their complete native read transactions. Their initial full verification, reference preflight and commitment scans are unchanged and precede the difference work counter. Initialization is not incremental or sparse. Existing inventory limits and snapshot-age clocks remain active after ownership moves; the difference adds its own lifetime clock and budgets.

## Ordered observations

`page(cursor, requested_rows)` returns ordered `ReplicaInventoryDifferenceRow` values across object IDs, reference names, transaction IDs and retained event IDs, in that table order. Within each table the native key order is preserved.

- `SourceOnly(source)` observes a stored key present only in the source pin.
- `TargetOnly(target)` observes a stored key present only in the target pin. It does not propose removing target history.
- `Different { source, target }` observes an equal reference, transaction or event key with different stored value length or commitment. Divergent transaction or event IDs remain explicit collision observations; they must not be overwritten or accepted as merge authority.

Descriptors carry the native key, complete stored value length and value commitment. Equal records are omitted. Matching object IDs are checked using actual borrowed native value bytes on both sides, in addition to verified descriptor hashes; unequal bytes are an integrity error, never a replacement suggestion. Unreachable and unadvertised stored history participates because each input inventory includes all four complete native tables.

## Pages, continuation and bounds

A private cursor belongs only to its owning pair. It retains at most one pending descriptor and one seek key per side plus end flags. Passing a cursor from another pair is refused even if contents match. There is no serialization, durable read-transaction reconstruction or new-handle resume API for this pair cursor. Reopening requires two new actual inventories and a new comparison.

Output rows and logical descriptor bytes have independent page caps. A single-sided output costs one kind byte plus its descriptor weight; a paired output costs one kind byte plus both descriptor weights. Each descriptor weight is 49 plus the native key length. These logical sizes are not a wire format, total allocator usage or process RSS cap. Cursor metadata and native database caches are separate.

Scan work is bounded per page and cumulatively for the pair. Work counts one row and its full stored value bytes for each fetched descriptor. Matching object IDs require two additional charged native point probes and both complete value lengths before the byte comparison. Native pin budgets are charged as well. Reservations may remain conservatively consumed after an underlying pin operation fails; errors do not return an advanced cursor. Initial pin verification and commitment work and output metadata bytes are separate from this counter.

A page may contain no differences and still return `next`: a long equal prefix can consume its scan allowance while advancing bounded continuation state. Continue until `next` is absent. A row or atomic two-value comparison that cannot fit even an otherwise empty scan page returns a limit error rather than an endless nonprogressing cursor. An output row that cannot fit an empty output page also fails. The caller may receive an extra empty page to discover final end-of-input. Replaying an earlier cursor consumes the same owner's cumulative work; it does not reset limits.

## Default difference limits

| Field | Default |
|---|---:|
| `max_page_rows` | 1,024 output rows |
| `max_page_bytes` | 256 KiB logical output descriptors |
| `max_page_scan_rows` | 8,192 full value visits |
| `max_page_scan_bytes` | 128 MiB value bytes |
| `max_work_rows` | 100,000,000 cumulative value visits |
| `max_work_bytes` | 64 GiB cumulative value bytes |
| `max_duration` | 600 seconds from pair construction |

Each input pin retains its own potentially stricter work, age and maintenance limits. Pair limits never widen those allowances. Output storage is reserved once under both requested rows and the minimum logical row size; logical byte ceilings remain separate from vector representation and allocator costs.

## Native cost and lifecycle

Each fetched record opens an ordered range after the last admitted key. There is no prefix rescan and no whole-inventory collection, but this implementation performs a native ordered seek per fetched row; it is not a continuously held linear merge iterator. Equal object IDs add two point reads and a byte comparison. Value hashing reads complete values. No delta-only runtime bound, production capacity or performance gain is claimed.

Both native health guards, including protected storage witnesses where present, are checked at construction and page entry/exit. Inner scans use cooperative deadline checks and retain native budget enforcement without doing a witness filesystem read for each descriptor. Source and target snapshots remain stable after valid live writes or profile upgrades. A future inventory may observe new contents or refuse later corruption; an existing healthy pin retains its captured snapshot. Native pages remain pinned until the pair is dropped; age expiry rejects work cooperatively and does not forcibly release a forgotten owner.

The difference is a local read-only foundation. Sparse native intake, durable distributed progress, remote transport, authority admission, conflict resolution and editor integration remain separate work. It does not convert hash commitments into human authentication or shared publication permission.

See [implementation status](IMPLEMENTATION.md) for the executed integrated qualification; the [single inventory API](REPLICA-INVENTORY.md) documents complete initialization and durable single-pin navigation.
