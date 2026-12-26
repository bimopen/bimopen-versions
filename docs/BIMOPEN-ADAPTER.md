<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Experimental BIMopen native-record adapter

`bimv-bimopen` is an initial local adapter for preserving and comparing exported BIMopen native version-2 records. It can save those records as unattributed BIMopen Versions draft revisions, load earlier snapshots, and write a newly materialized native file. A separate [native-session API](INCREMENTAL-NATIVE-SESSIONS.md) accepts bounded declared record batches after one complete baseline validation. Its [native comparison/adoption API](NATIVE-COMPARISON.md) stages complete bounded changed records and explicitly advances local in-memory session evidence; file import, CLI diff and default integration profile 1 still use complete in-memory snapshots. File export streams validated rows to a staged native database. The opt-in [profile-2 integration workflow](INCREMENTAL-INTEGRATION.md) reuses a complete validated base and bounded endpoint deltas; each separate CLI command cold-opens the complete base again. The [local integration workflow](LOCAL-INTEGRATION.md) retains three-way record conflicts and explicit choices. Editor integration, qualified semantic integration and a complete collaboration workflow remain unfinished.

The native format is evolving. This adapter records its versioned projection separately from BIMopen Versions's general history engine. It does not freeze the native format or establish compatibility with unqualified future versions. See the [local delivery plan](LOCAL-FIRST-DELIVERY.md), [implementation status](IMPLEMENTATION.md), and [open contracts](OPEN-QUESTIONS.md).

The explicitly selected [DAG integration workflow](MERGE-DAG.md) adds workspace profile 3 and real model parent edges after a native repository capability upgrade. It keeps the same native codec-2/projection-1 records and bounded complete-base/endpoint-validation boundary. [Clean native-record rebase](NATIVE-REBASE.md) is available separately; native format conversion, qualified semantic integration and editor delivery remain unfinished. `bimopen history --dag` traverses all parents under graph limits; default linear history refuses merge revisions rather than hiding edges.

## Native 2027 archive

The archive comparison opens both revisions in one pinned read. Each
revision envelope is verified independently. If both envelopes point to
the same verified tree root, the second endpoint reuses its verification
while consuming its full logical input, metadata and record budgets.
Changed payloads are read and hash-checked from the commitments discovered
by the structural comparison in that comparison's pinned read. These
optimizations preserve exact record comparison; they provide no semantic
validation or additional identity guarantees.

The 2027 layout has its own archival descriptor under the generic
adapter contract. Use it to retain and reconstruct a quiescent file
such as a project, template or component.

```sh
bimv bimopen archive import project.bimv model.bpr --transaction "$TRANSACTION"
bimv bimopen archive import project.bimv updated.bpr \
  --expected-head "$PREVIOUS" --transaction "$NEXT_TRANSACTION"
bimv bimopen history project.bimv
bimv bimopen archive diff project.bimv "$PREVIOUS" "$REVISION" --table elements
bimv bimopen archive export project.bimv "$REVISION" restored.bpr
```

The first import requires an empty branch. Each update uses the exact
predecessor and writes only changed projected records. The predecessor's
declaration is checked before staging, and its records are verified during
the replacement comparison. An exact retry
returns the original receipt after checking the declaration and comparing
every retained record with the staged projection in one pinned traversal.
An unchanged input creates no receipt.
Source files open read-only. BIMopen Versions stages the complete projection on private
scratch storage in the repository directory. To limit payload scratch on an
update, pass `--max-spool-bytes BYTES` with `--expected-head`. This path stages
only added and changed payloads. It indexes addresses and commitments and
rereads records from the same pinned source, checking the exact bytes for
unchanged values. A point read that disagrees with the indexed commitment
aborts the operation. Set the spool limit to zero for a deletion-only or
unchanged update. This option bounds payload bytes and can increase latency.
Both update paths examine the complete source and predecessor.

`--max-staging-bytes` applies to indexed rows, keys, change references and
transient buffers. Without an override, the allowance is four times
`--max-total-bytes` plus four times 96 bytes per permitted native row. The
ordinary payload spool has its own bound derived from the native input limits.
These limits do not bound total disk usage or process RSS.
Export stages a private native database and checks the table inventory
before publishing a new path. A verification or staging failure leaves no
output, and publication never replaces an existing path. The default exporter
verifies the entire projection before reconstructing it. Use `--single-pass`
to verify the projection while staging its records. Both paths check the
adapter declaration and exact record bytes. The single-pass path had variable
latency at one million elements and is opt-in.

The default archive budget permits one million native rows and 512 MiB of
native keys and values. Metadata rows count toward these limits. For larger
inputs, choose `--max-records` and `--max-total-bytes` for both import and
export. Archive comparison has separate `--max-record-checks` and
`--max-input-bytes` limits. See the [one-million-element run](BENCHMARKS.md#native-archive-release-scaling-to-one-million-elements-2026-12-02)
for the exact options and measured resource use.

The descriptor uses table name and native key as record addresses.
Text keys retain their UTF-8 bytes, numeric keys use eight bytes
in big-endian order, and binary keys retain their exact bytes. All
values are opaque, including framed records, unknown fields, journal
rows and external reference metadata. A small table inventory record
preserves the presence of empty optional tables. The archive stores
the projected records without a duplicate native container. Unknown
table layouts and different native format versions fail explicitly.
External reference rows retain paths and metadata. Their target files
must be managed separately.

BIMopen modules can register document slots. The 2027 writer uses a
table with unsigned 64-bit keys and opaque byte values for each slot.
A populated slot uses key zero, and a registered slot may have an empty table.
For additional tables, the archive verifies the physical key and value types
and the slot's single-row layout. It retains the table name, presence and
exact value. Other layouts are rejected with the table name.

Archives with only built-in tables retain their original two-byte inventory.
An archive with slots appends a versioned, sorted list of slot table names.
Comparison reports slot additions and removals, including empty tables.
Slot payloads remain opaque. Archiving them provides no reference coverage
or semantic merge rules.

The archive declares representation-only identities and no reference
coverage. Structured integration requires an adapter with qualified
element identity, host-generated dependencies and placement rules.
Deriving an identifier from project ID and a replica-local sequential
number cannot establish a unique birth when disconnected replicas
allocate the same number. A host-provided birth identity is required
before the GUID projection can support such merges. Existing v2
projection and history commands retain their historical encoding.

Archive diff reports complete added, removed and modified row counts
by table. After opening the checked endpoints, it walks the changed tree
paths and resolves the resulting BLOB commitments directly. Each changed
payload is hashed before decoding, without a second revision-tree lookup
for that payload. Its sample limit defaults to 100, and `--limit 0` returns
only counts. `--table` filters the samples and the selected count
while preserving totals for all tables. Table creation and removal
appear separately, including changes to empty tables. Sampled keys are
UTF-8 text, decimal numeric IDs or hexadecimal binary keys. The
sample shows payload lengths and projected blob commitments. A move
between tables appears as a deletion and an addition at different
addresses. This comparison describes native row changes.

The comparison checks the format declarations with bounded lookups before
opening both compatible projections in one pinned read.
Large identical subtrees can reuse verified structural summaries,
while both endpoints still pay their logical verification budgets.
A separate tree walk skips equal subtrees and reads changed records.
The JSON `opening_work` field counts the verifier's internal work
units and `comparison` describes the separate walk. Neither is a
wall-clock measurement. The default comparison allows one million
node reads and 100,000 changed projected records, including the
inventory. Set `--max-node-reads` and `--max-changes` to adjust those
bounds. The default endpoint and comparison budget permits four million
logical record checks and 1 GiB of cumulative input. Override with
`--max-record-checks` and `--max-input-bytes`. An exhausted limit
fails before a report is published.

Initial capture and full-file updates traverse complete native rows.
Updates stage a bounded map and compare it with the complete retained
predecessor. Export streams the verified projection into a staged
database. Record and table structure are checked. Frame interpretation,
editor behavior, semantic validation and large-model qualification are
separate work.

To reconstruct without opening the repository, export the editor projection
and save its receipt as a JSON object. Use the explicit project ID supplied by
the host:

```sh
bimv bimopen archive materialize PROJECTION OUTPUT.bpr \
  --receipt RECEIPT.json --project PROJECT_ID
```

The command stages the native file, checks the exact projection receipt and
record stream, and publishes only a complete file at a new path. It preserves
the archive's native table records and inventory, including empty tables.
For detached transfers, pass `--expected-revision REVISION` and
`--expected-checksum CHECKSUM` from the supervising host or another
trusted record of the transfer. The revision is a receipt field. The
stream checksum binds the projection bytes, and the expected checksum
can be checked against a value supplied separately from both files.
A projection and receipt alone do not authenticate the sender.
It does not establish permanent element identity or enable editing a live
document. See [editor projection export](EDITOR-STDIO.md#export-an-exact-projection-to-the-host).


## Input and preservation boundary

Supply a quiescent exported copy. Close the editor or use a consistent
export. Copying a file while another process changes it cannot establish a
valid snapshot. If the read-only database reports that recovery is required,
prepare a clean copy through BIMopen before importing it. Versions does
not repair or write to the source file.

`native::read_exported_copy(path, limits)` opens the copy through redb's read-only backend and reads all records within one pinned transaction. It never opens the native editor's project abstraction, runs migrations, discards the journal, or retries a failed read with writable access. Files needing database repair are refused.

Supported input has exactly seven normal tables, with the version-2 native key/value types:

| Namespace | Native key | Retained value |
|---|---|---|
| `meta` | UTF-8 string | Exact bytes, including unknown metadata |
| `elements` | `u64` | Exact schema-1 element envelope |
| `types` | `u64` | Exact schema-1 element envelope |
| `views` | `u64` | Exact schema-1 element envelope |
| `blobs` | Binary bytes | Exact opaque bytes |
| `families` | `u64` | Exact opaque bytes |
| `journal` | `u64` | Exact element envelope or empty deletion marker |

All seven tables must exist, including empty ones. Extra normal tables, multimap tables, incorrect table types, unsupported format/version markers, and unsupported element envelopes fail explicitly. The required native version is the four-byte little-endian integer `2`; the format marker is `bimopen`. There is no fallback to JSON or automatic newer-version conversion.

Header and journal-header values must be bounded, well-framed MessagePack maps with string field names. Element envelopes must carry schema byte `1`, a well-framed named map, and an integer `id` matching the table key. An element ID cannot occur in more than one of `elements`, `types`, and `views`. Unknown supported fields remain byte-for-byte unchanged; header fields are not interpreted as element-envelope fields merely because their names coincide.

These checks do not validate geometry, document settings, model references, or whether every opaque family/blob payload is meaningful to the editor. A successful read or export does not prove that a model satisfies its application constraints.

The separate [recognized-reference inspector](NATIVE-REFERENCES.md) can audit declared ElementId paths and show direct incoming references without modifying records. Its coverage remains explicitly incomplete; it does not change archive validation, certify native semantics or authorize integration/deletion.

## Local versioning APIs

The library exposes `NativeSnapshot { records }`, a map from typed `RecordKey` values to raw byte vectors. `NativeSnapshot::validate(limits)` checks the supported envelope and resource bounds without normalizing the payloads. Native I/O and repository integration require the default `native` feature on supported native targets; framing, validation and comparison also build without that feature.

A typical library sequence is:

```rust,no_run
use bimv_bimopen::{AdapterLimits, NativeState, diff, native, repository};

// `repo` is an existing mutable local draft Repository. The caller has
// independently established that both exported copies share its lineage.
let limits = AdapterLimits::default();
let first = native::read_exported_copy("exported-copy.bimopen", limits)?;
let imported = repository::import_snapshot(&mut repo, &first, &request, limits)?;
let revision = imported.revision.expect("initial import creates a revision");
let retained = repository::load_snapshot(&repo, revision, limits)?;
let later = native::read_exported_copy("later-export.bimopen", limits)?;
let changes = diff(&retained, &later, NativeState::Recovered, limits, 100)?;
native::write_new(&retained, "restored-copy.bimopen", limits)?;
```

The excerpt assumes caller-owned `repo` and `request` values and an error-returning context. `ImportRequest` contains `branch`, `transaction`, `expected_head`, and `message`. The expected head supplies the local whole-branch compare-and-swap condition. An exact successful transaction retry with its original inputs returns its retained draft receipt. A changed transaction request is rejected; a no-change observation returns no new revision or durable transaction receipt.

Imports currently require `RepositoryProfile::LocalDraft`. They configure native draft commit limits from the supplied adapter limits; they do not widen the fixed signed-edit profile or attach authorship to a draft. Existing generic BIMopen Versions branch and history APIs remain available.

The adapter manifest binds the BIMopen Versions project to native version `2`, adapter projection `1`, and the local numeric identity scheme. Table keys are namespaced before projection into BIMopen Versions record identities. The stored record envelopes retain the original keys and payloads; loading rejects missing/incompatible manifests, foreign records and key/identity mismatches. Native blob keys are retained mappings, not accepted as BIMopen Versions cryptographic content commitments.

## Incremental batch sessions

`repository::session::NativeEditSession` is a separate library path for already retained native models. Opening validates the complete selected baseline in one pinned core traversal, including tree/blob hashes, manifest/project binding and canonical record projections. It borrows native payloads and derives record/byte accounting and maxima without building a complete native payload map. The shared validator also serves `NativeSnapshot::validate` and the full repository loader; the latter still materializes its returned snapshot. A temporary bounded set of saved u64 identities checks cross-namespace placement. Opening remains a full scan with O(saved IDs) identity memory, not constant-memory validation or a process-RSS bound. The session borrows `&Repository` and intersects request limits with the handle's configured `draft_limits()`; opening does not mutate those limits. `read_record` provides bounded raw bytes and their exact projected-envelope commitment. Prepared batches validate changed records, required metadata and the final placement of touched Element/Type/View identities, while preserving unchanged opaque namespaces and projection-v1 bytes.

Exact prepared operations belong to one private session association and retain bounded RAII reservations until dropped. New writes still require exact branch/head and record preconditions. Original successful retries are transition-verified and do not rewind the session's last validated revision. The API is local and unattributed; it is not a live editor feed, permanent identity scheme or semantic validator. See [incremental native sessions](INCREMENTAL-NATIVE-SESSIONS.md) for limits, restart/invalidation behavior and diagnostics. The CLI below continues to use complete exported snapshots; sessions do not change its import/export or comparison behavior.

The separate `prepare_comparison` producer validates changed native envelopes and touched Saved/Recovered identity neighborhoods against the session's exact private baseline. Complete owned raw events are independent of display samples. `adopt_comparison` acknowledges the consumed target only in memory, checking private base/evidence, storage health, local-draft profile and the selected branch's observed target head. No implicit merge or model write occurs. Maximum staging reservations share the session's outstanding-operation ledger; these are not total memory limits. A profile upgrade retires the session, and fresh model-batch writes recheck the local-draft profile atomically in the core writer. See [native comparison](NATIVE-COMPARISON.md) for counters and conservative-depth refusal/reopen boundaries.

## Command-line workflow

The `bimopen` commands operate on an existing BIMopen Versions repository and exported native copies. They do not require a credential store or introduce verified authorship. For example:

```sh
bimv init project.bimv --project 000102030405060708090a0b0c0d0e0f
bimv bimopen import project.bimv exported-copy.bimopen --expected-empty --transaction 101112131415161718191a1b1c1d1e1f --message "First native snapshot"
bimv bimopen history project.bimv
```

The project identifier above is an example public identifier; establish a distinct project/lineage binding for actual work. Import returns its transaction ID, original expected head, branch, revision and unattributed-draft status. When `--transaction` is omitted it generates a public retry ID, returned only on success. Supply an explicit transaction ID before the first submission when recovery must survive a lost response or uncertain failure; an unreported generated ID cannot be reconstructed from the failed response. Without an explicit expected head it uses the observed current branch head. To retry an acknowledged or uncertain import exactly, retain the original transaction, head condition, message and source contents; use `--expected-empty` for an originally empty branch or `--expected-head` with the original revision.

Replace `FIRST_REVISION` and `SECOND_REVISION` below with the full revision IDs returned by import/history:

```sh
bimv branch project.bimv proposal --from FIRST_REVISION
bimv bimopen import project.bimv later-export.bimopen --branch proposal --message "Updated native snapshot"
bimv bimopen history project.bimv --branch proposal --limit 50
bimv bimopen diff project.bimv FIRST_REVISION SECOND_REVISION --state recovered --limit 100
bimv bimopen export project.bimv FIRST_REVISION restored-copy.bimopen
```

History is newest-first, with `--start REVISION` for inclusive pagination and `--limit` from 1 to 1,000. Diff defaults to `--state saved`; its sample limit is 0 to 1,000 for each list, where zero requests counts only. Import, diff and export accept `--max-records`, `--max-record-bytes`, `--max-total-bytes`, `--max-key-bytes` and `--max-file-bytes`. Values are integer byte/count limits with the defaults below. Export defaults to the archive. Select a clean model state explicitly as described below.

## Comparison and working journal

`diff(before, after, state, limits, max_samples)` returns complete difference counts and bounded samples. Sample truncation is explicit. Native element IDs in the report are decimal strings so large `u64` values remain exact in JSON consumers.

Two comparisons are reported together:

- Raw-record differences cover all namespaces, including metadata, header, journal, blobs and families, regardless of the selected element state.
- Element-envelope differences combine the saved `elements`, `types`, and `views` namespaces by numeric ID. `NativeState::Saved` compares those saved envelopes. `NativeState::Recovered` first overlays journal entries: an empty value deletes that ID, while a nonempty value adds or replaces its envelope.

The diff state choice changes the element comparison projection. It leaves the retained model and journal untouched. Export has a separate state choice.

Added, removed and modified elements describe presence and exact envelope bytes. Optional before/after kind strings summarize a supported envelope field. Each preview is limited to 256 UTF-8 bytes at a character boundary; `before_kind_truncated` and `after_kind_truncated` explicitly indicate shortened previews. The archived envelope itself remains complete. Moving an unchanged envelope between element/type/view tables produces raw-record changes without inventing a new element difference. Header-only or resource-only changes remain visible as record differences even when the element count is zero.

Byte equality is not geometric equivalence, and a modified envelope does not identify which property changed. The comparison API does not merge geometry/properties, repair references or infer dependencies. The default [local integration workflow](LOCAL-INTEGRATION.md) provides conservative whole-record alternatives, persistent conflict choices and an explicit unvalidated result. A separate [profile-2 path](INCREMENTAL-INTEGRATION.md) preserves that whole-record boundary while producing plans from complete bounded endpoint deltas after full base validation. It accepts clean saved states only and refuses journals rather than silently materializing a recovered document.

## Export a model state

```sh
bimv bimopen export project.bimv "$REVISION" archive.bimopen
bimv bimopen export project.bimv "$REVISION" saved.bimopen --state saved
bimv bimopen export project.bimv "$REVISION" recovered.bimopen \
  --state recovered --placements placements.json
bimv bimopen deliver project.bimv "$REVISION" offline-delivery.bimopen
```

- The archive retains all native rows, including the saved header and the working journal.
- Saved export writes the saved header and element tables and omits the journal rows and journal header.
- Recovered export uses the journal header when present, removes records marked by empty journal values and writes nonempty journal values to their declared tables. The exported journal is empty.

`bimopen deliver` materializes the same exact retained revision and returns
an ephemeral `delivery_receipt` on stdout with `status: "local_export_only"`,
the project and revision IDs, export mode, native codec, record counts, and
`semantically_validated: false`. It does not write a manifest or attach the
receipt to the output file. Local drafts have no verified author or issuer;
the adapter does not establish a delivery base, produced-document inventory,
complete offline dependency closure, approval, or semantic validity. Treat
this as an offline file export, not a complete or approved BIM delivery.

The native v2 journal encodes element IDs and values but has no
destination table field. BIMopen owns the placement decision. For a
revision with nonempty journal rows, pass a version-1 JSON declaration
from the host. Use the full selected BIMopen Versions revision ID and exactly one
entry for every nonempty journal row. IDs are decimal strings. Table
names are `element`, `type` and `view`. For example, for a revision
whose only journal upsert is ID 42:

```json
{
  "version": 1,
  "revision": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "placements": [{"id": "42", "table": "view"}]
}
```

Omit the declaration for a journal containing only deletions or a
header change. BIMopen Versions rejects a stale declaration, duplicate IDs, missing
destinations and entries that name no upsert. The CLI bounds the
declaration to 64 MiB. It checks the declaration's coverage and the
native envelopes, while the caller supplies the placement semantics.

All modes create a new file without replacing an existing path. They
retain blobs, families and other metadata, including unknown records.
Resources are retained even if the chosen state no longer uses them.
Export leaves the stored revision and its journal available. The
supported layout is native v2. A newer host codec or editor workflow
requires separate qualification.

Export makes one complete pinned traversal and validates the input
before publishing a staged database. It avoids building a complete
map of native payload bytes in process memory. Validation still
retains a bounded saved-ID set, and recovery also retains the supplied
placement map and stages the journal in the temporary database. Native
caches, file buffers and scratch writes contribute separately to resource use.

## Identity and lineage

Native `u64` IDs belong to a caller-established document lineage. Native files do not currently supply a global project UUID. Filenames, descriptive names and equal numeric IDs cannot establish that lineage.

IDs can be reused after undo or delete/recreate operations; disconnected additions can allocate the same number. An exact envelope comparison does not resolve those identity ambiguities. Importing unrelated projects into the same branch or using this report as proof that concurrent additions identify the same object is unsupported. A qualified persistent identity mapping and conservative integration rules remain separate work.

## Export, limits and failure handling

`native::write_new(&snapshot, destination, limits)` validates the snapshot, creates all seven tables in a private staging file, commits with immediate two-phase database durability, closes and synchronizes the file, then publishes it without replacing any existing destination. Unix also synchronizes the containing directory. Existing files and symbolic links are not overwritten. Failed preparation cleans up its staging file. An error after publication can leave a complete destination present; inspect the result before retrying with another path.

The guarantee is preservation of supported table keys and values, not byte-identical database files, page placement, file length, or filesystem allocation. Export may change those physical properties. It does not convert native versions or rewrite historical revisions.

Default `AdapterLimits` are:

| Limit | Default |
|---|---:|
| Retained records across all namespaces | 1,000,000 |
| Value bytes per record | 64 MiB |
| Aggregate native key plus value bytes | 512 MiB |
| Native key bytes per record | 4,096 |
| Native database apparent file length | 8 GiB |

MiB/GiB use binary units. Callers may provide explicit different limits. Input row counts and raw byte quotas are checked before retaining those rows. The output file-length cap is checked after construction and before publication; it is not a temporary-disk reservation or a cap on bytes allocated during staging.

Native file import, full-snapshot comparison and default integration profile 1 materialize complete bounded snapshots and additional projection/comparison structures. Export streams rows. These operations inspect all N records and bytes; changing one element through full-file import still requires complete processing. Native sessions pay full baseline validation at opening, then prepare declared record batches or complete two-way deltas through bounded probes and private inherited evidence. The opt-in [profile-2 integration workflow](INCREMENTAL-INTEGRATION.md) reuses one completely validated base for bounded three-way whole-record planning and persistent decisions, without materializing all three endpoint snapshots. Its cold-open helpers and each separate CLI invocation still repeat that complete-base validation. Endpoint/history limits can refuse broad or conservatively unprovable changes; there is no hidden complete-target fallback. These library boundaries do not connect an editor change feed or establish semantic integration. Logical limits do not bound total process RSS, allocator overhead, native caches or elapsed time. Synthetic named measurements remain separate from real model/geometry capacity and production qualification.

## Qualification status

The initial tests cover exact raw round trips, unknown metadata/header fields, journal retention, empty tables, binary blob keys, family data, read-only access, source-byte preservation, strict schemas, unsupported versions, malformed IDs, quotas, staging cleanup and no-overwrite publication. Repository tests exercise local history and draft import/export independently of editor integration. Exact executed suite/platform evidence belongs in [implementation status](IMPLEMENTATION.md).

Command-line qualification is tracked with the executed evidence in implementation status. No editor overlay, native editor save hook, semantic merge, network exchange, shared admission, or production storage qualification is implied. Independent model/history floors and explicit recovery are documented separately in [model/history durability](MODEL-HISTORY-DURABILITY.md); administrative recovery and further filesystem, platform, power-loss and long-history qualification remain open.
