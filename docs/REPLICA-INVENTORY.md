<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Pinned native replica inventory

`Repository::replica_inventory(ReplicaInventoryLimits)` opens a read-only inventory of a completely verified LocalDraft repository. The native-store API supports linear, merge-DAG and retained-reference-event capabilities. Signed-authority base roles and unsupported storage families are refused. It does not upgrade or repair storage.

The inventory includes all stored objects, references, transaction receipts and reference events, including historical objects unreachable from current heads and references that were never advertised. It is a native storage view, independent of application adapters. It neither grants intake authority nor establishes user identity.

The [local comparison CLI](PAIRED-INVENTORY-CLI.md) captures two actual verified inventories and emits bounded redacted differences. Each invocation repeats full initial native verification; its stdout does not contain a durable navigation cursor.

## One captured snapshot

`PinnedReplicaInventory<'repo>` borrows the repository and owns one actual native read transaction until dropped. Complete intrinsic verification, project/profile checks and protected storage-health checks precede exposure. A separate bounded reference-name preflight and a complete descriptor-commitment scan are also part of opening.

Opening is therefore full-repository work. Native closure/history verification can revisit records within its own limits; the API does not promise a total linear-time traversal, an incremental closure algorithm or constant-time opening. `summary().verification` describes the completed native verification; the separate `work()` counters describe the inventory operations below.

Later writes and capability upgrades do not change the captured rows. Navigation continues to describe the original profile and contents rather than silently following current heads. Live protected-storage health is still checked at operation boundaries. The captured summary and work-counter getters are observations, not fresh health checks or promises of continuing availability.

A long-lived pin can retain old database pages while concurrent writes proceed. Age expiry causes cooperative refusal of later operations; there is no background task that drops a forgotten handle. Drop the inventory explicitly when the session no longer needs its snapshot.

## Rows and logical commitments

The order is object IDs, reference names, transaction IDs, then reference-event transaction IDs. Ordering within each category is native key order. The four public key forms are:

| `ReplicaInventoryKey` | Stored value |
|---|---|
| `Object(ContentId)` | Complete native object bytes, retaining their content ID |
| `Reference(String)` | Empty bytes for an empty branch, or its immutable head ID |
| `Transaction(TransactionId)` | Exact stored 64-byte request/revision receipt row |
| `RefEvent(TransactionId)` | Complete canonical retained reference-event bytes |

`ReplicaInventoryRow` contains the key, complete value length and SHA-256 value commitment. An empty reference is present with length zero and the hash of empty bytes; it is not an absent key. Reference-event descriptors bind their stored key to the event's project and transaction context. Native objects must hash to their actual object IDs.

`ReplicaInventorySummary` captures project, optional protected replica label, exact `LocalDraftCapabilities`, capability flags, all four counts, total rows, logical descriptor bytes, full verification report and the logical inventory commitment. The commitment uses domain `bimv/replica-inventory/v1`, project, exact storage-profile marker, category counts and every ordered descriptor with explicit key framing, value length and value hash. The replica label is separate from this logical-content commitment.

Hashes detect differences relative to an independently retained expected value. They do not authenticate a participant, prove ownership or declare a model semantically valid. Public summaries, row descriptors and byte ranges cannot construct a private native admission proof.

## Bounded pages and ranges

`page(cursor, requested_rows)` returns `ReplicaInventoryPage { rows, next }`. Pass `None` to start. When `next` is present, pass its borrowed cursor to the next page on the same owner. Private cursor association rejects a cursor from another inventory, even when the project and logical contents match.

```rust
let inventory = repository.replica_inventory(ReplicaInventoryLimits::default())?;
let mut cursor = None;
loop {
    let page = inventory.page(cursor.as_ref(), 128)?;
    for row in &page.rows {
        // Retain or compare the complete descriptor, without treating it as admission.
        consume(row);
    }
    cursor = page.next;
    if cursor.is_none() {
        break;
    }
}
```

Pagination seeks ordered ranges after the last returned key; it does not rescan the preceding prefix. A bounded lookahead determines whether another page exists. Both requested row count and logical descriptor-byte count can end a page. If even the first descriptor cannot fit, the operation fails instead of returning a nonadvancing page. Page storage is preallocated once within the configured row/byte bound.

`read(key, offset, length)` returns a `ReplicaInventoryRead` containing the key, full value length and commitment, requested offset and owned range bytes. The complete selected value is validated and hashed even if the requested range is short or empty. A small range is consequently not a proportional-work guarantee for a large value. Absent keys, offset overflow, out-of-range spans and unsupported event keys are refused. A zero-length read at the exact value end is valid.

## Work and memory bounds

`ReplicaInventoryLimits` embeds the existing `MaintenanceLimits` and adds:

| Field | Default | Scope |
|---|---:|---|
| `max_rows` | 12,500,000 | Complete captured row count |
| `max_descriptor_bytes` | 1 GiB | Complete logical inventory descriptor size |
| `max_page_rows` | 1,024 | Maximum requested descriptors per page |
| `max_page_bytes` | 256 KiB | Logical descriptor bytes returned per page |
| `max_read_bytes` | 1 MiB | Owned bytes returned by one range read |
| `max_work_rows` | 50,000,000 | Cumulative inventory row work on this owner |
| `max_work_bytes` | 32 GiB | Cumulative complete value bytes examined by inventory work |
| `max_snapshot_age` | 600 seconds | Cooperative lifetime from initial capture |

These limits intersect with maintenance counts, object/event size, complete verification, pending-work, scratch and duration limits. Setting a generous inventory cap does not widen the embedded maintenance allowance. The inventory `max_descriptor_bytes` counts its own logical descriptors; the similarly named maintenance field retains its separate existing verification meaning.

`ReplicaInventoryWork { rows, value_bytes }` is cumulative across the initial descriptor-commitment scan, page visits, lookahead and point operations. Initial complete native verification and the reference-name preflight are separately bounded and excluded from this counter. A page lookahead charges the examined value even though that descriptor is not returned. Point probes charge a row before lookup, including an absent key; an existing value's complete byte length is charged before subsequent range validation. Work already accepted before a later error remains visible. A quota refusal never exposes a partial successful page or range.

A descriptor's logical size is 49 bytes plus its key length. Logical descriptor/page caps, returned-range caps and native scratch bounds are not total allocator or process-RSS limits. Native mapped pages, storage caches, page vector representation, string metadata and caller-retained output have distinct costs. Callers can retain multiple returned pages or ranges; this API does not meter their aggregate ownership after return.

Deadline and snapshot-age checks are cooperative. Full-value hashing and filesystem/native operations cannot be preempted by these checks. A pin does not become a permanent verification cache when its deadline expires.

## Durable navigation checkpoints

`checkpoint(cursor)` produces a `ReplicaInventoryCheckpoint` for an actual protected inventory. With no cursor it records the beginning. To record progress, use an actual returned continuation cursor; the end of pagination is not represented by `checkpoint(None)`.

The bounded canonical `GBRCP001` encoding contains project, protected replica label, logical inventory commitment, DAG/event flags and an optional navigation key. It is at most 204 bytes. Decoding strictly checks complete framing, widths, capabilities, branch names and trailing data before allocating the bounded optional name. Decoding creates navigation data only.

To resume after closing the process or repository:

1. Decode the saved checkpoint.
2. Open the repository and construct a **new** `replica_inventory`, including complete verification and commitment calculation.
3. Call `inventory.resume(&checkpoint)` and use the returned private cursor with `page`.

Resume checks exact project, replica label, logical commitment and capability flags, then verifies that the optional navigation key exists in this actual pin. Changed context refuses. It never restores a persisted database read transaction, trusts a public descriptor as native verification or skips the new complete opening.

Protected replica labels are persisted storage context, not uncloneable physical identities. A byte-identical copy of a repository can retain the same label. The checkpoint proves neither which machine supplied it nor that a receiver stored any earlier rows. It is a navigation hint, so an untrusted checkpoint must not authorize skipping required reception or admission checks. Readable legacy storage without a protected replica label supports inventory reads but cannot mint or resume this persistent context.

## Integration boundary

This API has no writer, model-head advancement, sparse intake, transport service, authenticated peer or automatic selection of a shared latest revision. It preserves supported native bytes and complete retained history. Any future exchange consumer must independently bind received bytes to actual verified closure and apply its guarded atomic union; a matching inventory commitment alone does not perform that work.

The current [resumable archive transfer](RESUMABLE-TRANSFER.md) operates on complete canonical archive row chunks. This pinned native inventory is a separate read-only interface and does not silently change existing exchange or backup framing. See [offline exchange](OFFLINE-EXCHANGE.md) and [native storage recovery](MODEL-HISTORY-DURABILITY.md) for their distinct publication and recovery contracts.

The [paired inventory view](PAIRED-REPLICA-INVENTORY.md) compares two actual native pins without authorizing merge, intake or target-only deletion. Both complete opening costs and independent pin limits remain in force.
