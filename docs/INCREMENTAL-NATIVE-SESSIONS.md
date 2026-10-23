<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Incremental native-record sessions

The experimental `gitb_bimopen::repository::session` API applies declared native-record batches after one complete baseline validation. It supports local, unattributed draft repositories, native codec version 2 and the unchanged adapter projection version 1. Existing record, revision and transaction identities remain unchanged.

The session checks saved record envelopes and namespace placement. It does not establish model semantics, permanent object identity, document lineage, authorship, shared admission or editor correctness. Callers must establish that imported native copies belong to their intended document lineage. Numeric native identifiers can be reused.

## Open, preview, prepare and commit

1. `NativeEditSession::open` borrows a selected repository mutably, checks its local-draft profile and fully loads and validates the selected revision through the existing adapter. It derives exact raw record count and key/value byte totals, then releases the full snapshot. This opening cost remains proportional to the complete selected snapshot. It also installs the session's derived in-memory core request limits on that repository handle; dropping the session does not restore previous limits.
2. `read_record` returns bounded owned native bytes and the core blob commitment of their complete projected envelope. An absent record is `None`; a present empty record has a commitment and an empty value. Previews are caller-owned allocations, separate from the outstanding-batch ledger.
3. `prepare` accepts a `NativeBatch` with the exact project, branch, baseline revision, projection, codec, transaction and declared changes. Each change supplies its exact previous envelope commitment or expected absence, plus replacement bytes or deletion. A cheap complete input-size pass precedes replacement parsing and staging allocations.
4. `commit` checks the storage gate and the prepared operation's private session association, then delegates the exact bounded request to the native draft writer. Fresh success advances the cached baseline from the validated batch and acknowledged revision, without a fallible post-write reload.

Preparation validates changed envelopes, required format/version/header metadata and the final placement of each touched numeric identity across Element, Type and View. A placement move must delete and add its rows in the same batch. Untouched unknown fields and opaque records remain exact bytes. Journal records follow the existing saved-envelope checks; this does not make them editor undo operations or satisfy the separate clean-archive requirements of merge planning.

Empty declared batches are rejected. A nonempty batch that replaces bytes with identical bytes can still produce a durable revision with zero changed native records. Counts describe declared rows and actual byte differences separately.

## Private baseline and exact retry

Public `BaselineSummary` fields are diagnostic data, not a transferable validation certificate. The session privately associates prepared operations with itself. `PreparedNativeBatch` has no public constructor, serialization, deserialization or cloning capability, and cannot be committed through another session.

A historical validated baseline is permitted. It does not bypass the writer's expected branch head or record preconditions for new work. An exact retained success is checked before the current cursor guard and its immutable transition is verified. A retained or racing exact retry returns its original revision without rewinding or adopting a newer session cursor. Reusing a transaction for different input fails.

`baseline()` returns the last cached validated revision even after invalidation. Reading this summary is not a current branch-head, storage-health or freshness check. `pending()` likewise reports local outstanding reservations.

## Bounds and failure behavior

Default session limits supplement the existing adapter limits:

| Limit | Default |
|---|---:|
| Declared changes per batch | 10,000 |
| Raw keys, replacements, branch and message per batch | 16 MiB |
| Copied projected preimage envelopes per preparation | 32 MiB |
| Native record point probes per preparation | 30,000 |
| Outstanding prepared batches per session | 32 |
| Outstanding retained canonical bytes and fixed metadata | 128 MiB |

A point probe is one record lookup, including an absent lookup. Its underlying immutable-tree traversal and native page/cache work are separate. The final record count and raw key/value totals must satisfy adapter limits. Cached maximum key/value lengths are conservative upper bounds and do not shrink after deletion.

An RAII reservation charges each prepared operation until it is dropped, including across borrowed retries. Failed preparation releases its reservation. These bounds do not include caller-owned batch inputs, previews, allocator slack, temporary lookup/index overhead, native caches or total process RSS. Limits combine: a large per-record adapter allowance does not override a smaller complete-batch or preimage allowance.

Active preview, preparation and commit calls recheck `Repository::check_storage_health`. That read-only gate checks retained native floor/witness consistency and handle poison; it does not scan complete content, authenticate users or prove freshness beyond retained evidence. Legacy read-only handles retain their weaker storage boundary and gain no write permission through a session.

Detected core integrity, missing-content, storage and uncertain-outcome failures retire the session's cached validation context. Retrying requires a new complete validated opening after the underlying problem is handled. Ordinary caller limits, stale heads, precondition failures and transaction-input conflicts do not advance the cursor. Fixed malformed structural encodings are integrity failures, distinct from an intentionally small caller payload allowance. A new-key projection collision rejects that operation; prefix mismatch alone does not prove corruption of a different valid baseline key.

Prepared operations are in-process objects, not durable editor events or restartable operation logs. Cancellation drops them and releases their reservations. The API implements neither a live editor feed nor automatic following of another revision; complete native import/export and semantic integration remain separate operations.
