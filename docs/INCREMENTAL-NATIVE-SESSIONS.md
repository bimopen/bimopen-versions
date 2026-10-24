<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Incremental native-record sessions

The experimental `gitb_bimopen::repository::session` API applies declared native-record batches after one complete baseline validation. Its [bounded native comparison](NATIVE-COMPARISON.md) API also prepares complete owned record deltas and explicitly adopts a validated target into the same in-memory session. It supports local, unattributed draft repositories, native codec version 2 and the unchanged adapter projection version 1. Existing record, revision and transaction identities remain unchanged.

An opt-in [indexed native facade](INCREMENTAL-REFERENCE-INDEX.md) additionally stages recognized-reference updates before ordinary native batch publication. It owns its session/index together; comparison adoption, rebase and editor following are not exposed through that initial facade.

The session checks saved record envelopes and namespace placement. It does not establish model semantics, permanent object identity, document lineage, authorship, shared admission or editor correctness. Callers must establish that imported native copies belong to their intended document lineage. Numeric native identifiers can be reused.

## Open, preview, prepare and commit

1. `NativeEditSession::open` borrows a selected `&Repository`, checks its local-draft profile and validates the complete selected revision in one pinned core traversal. It checks tree/blob hashes, exact project-bound manifest and canonical record projections while borrowing native payload slices. A shared validator derives exact raw record count, key/value byte totals and maxima, and temporarily retains bounded saved numeric IDs to reject duplicate Element/Type/View placement. It does not build a complete native payload map. Opening still scans all records and bytes, with O(saved IDs) temporary identity memory; it is not constant-memory validation or a process-RSS bound. The session intersects its request caps with the configured caps exposed by `Repository::draft_limits()`; opening does not mutate the repository handle's limits. Multiple sessions and explicit external publication can share the handle.
2. `read_record` returns bounded owned native bytes and the core blob commitment of their complete projected envelope. An absent record is `None`; a present empty record has a commitment and an empty value. Previews are caller-owned allocations, separate from the outstanding-batch ledger.
3. `prepare` accepts a `NativeBatch` with the exact project, branch, baseline revision, projection, codec, transaction and declared changes. Each change supplies its exact previous envelope commitment or expected absence, plus replacement bytes or deletion. A cheap complete input-size pass precedes replacement parsing and staging allocations.
4. `commit` checks the storage gate, local-draft profile and prepared operation's private session association, then delegates the exact bounded request to a core entry point that rechecks the local-draft profile atomically inside the writer transaction. Fresh success advances the cached baseline from the validated batch and acknowledged revision, without a fallible post-write reload.

`NativeSnapshot::validate`, the complete repository loader and session opening share the same native-envelope validation rules. The full loader still owns a complete payload map for its caller; session opening retains only the completed counters after validation. Neither borrowed traversal prefixes nor provisional counters are accepted as a validated baseline.

Preparation validates changed envelopes, required format/version/header metadata and the final placement of each touched numeric identity across Element, Type and View. A placement move must delete and add its rows in the same batch. Untouched unknown fields and opaque records remain exact bytes. Journal records follow the existing saved-envelope checks; this does not make them editor undo operations or satisfy the separate clean-archive requirements of merge planning.

Empty declared batches are rejected. A nonempty batch that replaces bytes with identical bytes can still produce a durable revision with zero changed native records. Counts describe declared rows and actual byte differences separately.

## Private baseline and exact retry

Public `BaselineSummary` fields are diagnostic data, not a transferable validation certificate. The session privately associates prepared operations with itself. `PreparedNativeBatch` has no public constructor, serialization, deserialization or cloning capability, and cannot be committed through another session.

A historical validated baseline is permitted. It does not bypass the writer's expected branch head or record preconditions for new work. An exact retained success is checked before the current cursor guard and its immutable transition is verified. A retained or racing exact retry returns its original revision without rewinding or adopting a newer session cursor. Reusing a transaction for different input fails.

`baseline()` returns the last cached validated revision even after invalidation. Reading this summary is not a current branch-head, storage-health or freshness check. `pending()` reports only local outstanding reservations, without checking current storage health or branch freshness.

An opening also captures the repository's DAG capability privately. A later role or capability upgrade retires that session before new preparation, comparison, adoption, prepared commit or bounded record read; the cached public baseline remains diagnostic only. Enabling DAG capability does not change the public local-draft role, so both facts are checked independently. The early exact-retry lookup uses `retained_draft_receipt_capability` to compare the expected capability inside its pinned receipt read; this leaves general historical receipt inspection unchanged. Fresh model writes and racing exact retentions compare that capability inside the same native writer transaction. A new complete opening can operate on a supported DAG-capable repository.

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

An RAII reservation charges each prepared operation until it is dropped, including across borrowed retries. Model batches and prepared comparisons share the same per-session count/byte ledger. A comparison reserves its entire configured maximum staging allowance plus fixed prepared-object metadata before staging, rather than only its final retained payload. Failed preparation releases its reservation. These bounds do not include caller-owned batch inputs, previews, allocator slack, temporary lookup/index overhead, native caches or total process RSS. Limits combine: a large per-record adapter allowance does not override a smaller complete-batch or preimage allowance. The ledger is not a global process cap; independently retained sessions have independent ledgers.

Active preview, preparation, comparison, adoption and commit calls recheck `Repository::check_storage_health` and the local-draft profile. A profile upgrade retires the session and requires a new supported opening. That read-only gate checks retained native floor/witness consistency and handle poison; it does not scan complete content, authenticate users or prove freshness beyond retained evidence. Legacy read-only handles retain their weaker storage boundary and gain no write permission through a session.

Detected core integrity, missing-content, storage and uncertain-outcome failures retire the session's cached validation context. Retrying requires a new complete validated opening after the underlying problem is handled. Ordinary caller limits, stale heads, precondition failures and transaction-input conflicts do not advance the cursor. Fixed malformed structural encodings are integrity failures, distinct from an intentionally small caller payload allowance. A new-key projection collision rejects that operation; prefix mismatch alone does not prove corruption of a different valid baseline key.

Prepared operations are in-process objects, not durable editor events or restartable operation logs. Cancellation drops them and releases their reservations. The API implements neither a live editor feed nor automatic following. `prepare_comparison` produces a complete bounded owned delta; a consumer can inspect or apply that result and then explicitly call `adopt_comparison`. Adoption changes only the session cursor/evidence, with private base, profile, storage and observed branch-head guards. It writes no repository data and has no unconditional repeated-adoption promise. Unknown or excessive conservative depth evidence refuses preparation; a caller may explicitly drop the session and fully validate a selected revision in a new opening. There is no hidden full-snapshot fallback. Complete native import/export and semantic integration remain separate operations.

## Measured scope

The [native-session report](benchmarks/incremental-native-sessions-2026-10-23.json) measures the actual API at 100k, 500k, 1M and 10M structural Element records, plus ten raw rows covering all native namespaces. It matches signed implementation `bfd7a104837e1619a4f73a1653aaa24ab67872e6`; all 117 build-input hashes and the single release executable are retained. This is an in-memory synthetic snapshot import and local-session workload, not native file decoding or an editor benchmark.

Fixture creation, complete import and complete session opening are separately timed. At 10M, import takes 209.730 seconds and opening 128.372 seconds. The subsequent 101 distinct one-record writes have durable commit p50/p95 9.755/11.027 ms, preparation 0.490/0.684 ms, preview 0.190/0.294 ms and exact retry 0.519/0.725 ms. These are separate phase quantiles, not an additive end-to-end percentile. The first preview is 46.022 ms and remains included in the samples; no cold-cache condition is claimed.

Each preparation makes three logical record probes and copies 48 projected preimage bytes. Three additional commits test an atomic placement move and present-empty insertion/deletion; a late historical retry leaves the cursor/head/witness unchanged and reservations return to zero. Normal reopen checks all 104 parent links and 282 historical/current raw-record points. Through 1M, complete snapshot equality and an independent full-import root oracle also pass outside edit timers; that post-edit full oracle is omitted at 10M.

The 10M whole-process peak of 6,953,940 KiB (6,790.96 MiB) includes fixture/projection construction, full baseline validation and native caches. It is not steady-session memory. The one-run repeated-key workload does not qualify arbitrary edits, long histories, complete retained-graph maintenance, actual building geometry, editor following, semantic validity or concurrent/network collaboration. See [benchmark results](BENCHMARKS.md) for all phase statistics, raw samples, quotas and remaining boundaries.

## Streaming-baseline requalification

The [separate streaming report](benchmarks/streaming-native-sessions-2026-10-23.json) measures signed implementation `5248402a1e40b4a934cd26310af1531996593ded`, with 119 unchanged build-input hashes and one executable across the same four sizes. The harness bytes, every initial revision and the complete initial write-statistics objects match the pinned earlier report. The baseline implementation changes to borrowed complete validation; projection and workload do not change. Separate runs, ordinary caches and shared scheduling do not establish a controlled causal performance comparison.

At 10M, full import takes 200.774 seconds and complete session opening 123.260 seconds. The 101 one-record operations have commit p50/p95 9.245/10.997 ms, preview 0.207/0.324 ms, preparation 0.515/0.773 ms and exact retry 0.587/0.765 ms. The first preview, included in all 101 samples, is 4.372 ms; maximum commit is 24.660 ms. Phase percentiles describe separate timers and are not additive end-to-end percentiles. Three supplemental commits are timed together outside those samples; late retry, reservation release, reopen/history and point checks retain the earlier workload boundaries. Full post-edit snapshot/root oracles run only through 1M; the 10M full oracle remains explicitly omitted.

Whole-process peak at 10M is 6,954,180 KiB (6,791.19 MiB), including fixture construction, full import/opening and caches. It does not isolate opening or steady-session memory and provides no measured memory-improvement claim. Opening still scans all bytes and retains temporary O(saved IDs) identity memory. Broad batches, arbitrary tree shapes, editor feeds, permanent identity, semantic validation, long-history maintenance, concurrent/network use and production stability remain outside this measurement. See [benchmark results](BENCHMARKS.md) for every size, first/maximum observations and the preserved historical report.
