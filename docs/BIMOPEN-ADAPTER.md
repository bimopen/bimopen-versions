<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Experimental BIMopen native-record adapter

`gitb-bimopen` is an initial local adapter for preserving and comparing exported BIMopen native version-2 records. It can save those records as unattributed GitB draft revisions, load earlier snapshots, and write a newly materialized native file. A separate [local integration workflow](LOCAL-INTEGRATION.md) now retains three-way record conflicts and explicit choices. Editor integration, qualified semantic integration and a complete collaboration workflow remain unfinished.

The native format is evolving. This adapter records its versioned projection separately from GitB's general history engine. It does not freeze the native format or establish compatibility with unqualified future versions. See the [local delivery plan](LOCAL-FIRST-DELIVERY.md), [implementation status](IMPLEMENTATION.md), and [open contracts](OPEN-QUESTIONS.md).

## Input and preservation boundary

Supply a quiescent exported copy. Closing the editor or using a qualified consistent export is necessary; copying a file while another process changes it does not establish a valid snapshot. Keep the original separately.

`native::read_exported_copy(path, limits)` opens the copy through redb's read-only backend and reads all records within one pinned transaction. It never opens the native editor's project abstraction, runs migrations, discards the journal, or retries a failed read with writable access. Files needing database repair are refused.

Supported input has exactly seven normal tables, with the current native key/value types:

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

## Local versioning APIs

The library exposes `NativeSnapshot { records }`, a map from typed `RecordKey` values to raw byte vectors. `NativeSnapshot::validate(limits)` checks the supported envelope and resource bounds without normalizing the payloads. Native I/O and repository integration require the default `native` feature on supported native targets; framing, validation and comparison also build without that feature.

A typical library sequence is:

```rust,no_run
use gitb_bimopen::{AdapterLimits, NativeState, diff, native, repository};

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

Imports currently require `RepositoryProfile::LocalDraft`. They configure native draft commit limits from the supplied adapter limits; they do not widen the fixed signed-edit profile or attach authorship to a draft. Existing generic GitB branch and history APIs remain available.

The adapter manifest binds the GitB project to native version `2`, adapter projection `1`, and the local numeric identity scheme. Table keys are namespaced before projection into GitB record identities. The stored record envelopes retain the original keys and payloads; loading rejects missing/incompatible manifests, foreign records and key/identity mismatches. Native blob keys are retained mappings, not accepted as GitB cryptographic content commitments.

## Command-line workflow

The `bimopen` commands operate on an existing GitB repository and exported native copies. They do not require a credential store or introduce verified authorship. For example:

```sh
gitb init project.gitb --project 000102030405060708090a0b0c0d0e0f
gitb bimopen import project.gitb exported-copy.bimopen --expected-empty --transaction 101112131415161718191a1b1c1d1e1f --message "First native snapshot"
gitb bimopen history project.gitb
```

The project identifier above is an example public identifier; establish a distinct project/lineage binding for actual work. Import returns its transaction ID, original expected head, branch, revision and unattributed-draft status. When `--transaction` is omitted it generates a public retry ID, returned only on success. Supply an explicit transaction ID before the first submission when recovery must survive a lost response or uncertain failure; an unreported generated ID cannot be reconstructed from the failed response. Without an explicit expected head it uses the observed current branch head. To retry an acknowledged or uncertain import exactly, retain the original transaction, head condition, message and source contents; use `--expected-empty` for an originally empty branch or `--expected-head` with the original revision.

Replace `FIRST_REVISION` and `SECOND_REVISION` below with the full revision IDs returned by import/history:

```sh
gitb branch project.gitb proposal --from FIRST_REVISION
gitb bimopen import project.gitb later-export.bimopen --branch proposal --message "Updated native snapshot"
gitb bimopen history project.gitb --branch proposal --limit 50
gitb bimopen diff project.gitb FIRST_REVISION SECOND_REVISION --state recovered --limit 100
gitb bimopen export project.gitb FIRST_REVISION restored-copy.bimopen
```

History is newest-first, with `--start REVISION` for inclusive pagination and `--limit` from 1 to 1,000. Diff defaults to `--state saved`; its sample limit is 0 to 1,000 for each list, where zero requests counts only. Import, diff and export accept `--max-records`, `--max-record-bytes`, `--max-total-bytes`, `--max-key-bytes` and `--max-file-bytes`. Values are integer byte/count limits with the defaults below. Export always includes the journal and does not materialize a recovered-only document.

## Comparison and working journal

`diff(before, after, state, limits, max_samples)` returns complete difference counts and bounded samples. Sample truncation is explicit. Native element IDs in the report are decimal strings so large `u64` values remain exact in JSON consumers.

Two comparisons are reported together:

- Raw-record differences cover all namespaces, including metadata, header, journal, blobs and families, regardless of the selected element state.
- Element-envelope differences combine the saved `elements`, `types`, and `views` namespaces by numeric ID. `NativeState::Saved` compares those saved envelopes. `NativeState::Recovered` first overlays journal entries: an empty value deletes that ID, while a nonempty value adds or replaces its envelope.

The state choice changes only the element comparison projection. It does not discard, apply, or rewrite the retained journal, and it is not a complete recovered-document/header materializer. Export always retains the whole raw snapshot, including both header forms and the journal.

Added, removed and modified elements describe presence and exact envelope bytes. Optional before/after kind strings summarize a supported envelope field. Each preview is limited to 256 UTF-8 bytes at a character boundary; `before_kind_truncated` and `after_kind_truncated` explicitly indicate shortened previews. The archived envelope itself remains complete. Moving an unchanged envelope between element/type/view tables produces raw-record changes without inventing a new element difference. Header-only or resource-only changes remain visible as record differences even when the element count is zero.

Byte equality is not geometric equivalence, and a modified envelope does not identify which property changed. The comparison API does not merge geometry/properties, repair references or infer dependencies. The separate [local integration workflow](LOCAL-INTEGRATION.md) provides conservative whole-record alternatives, persistent conflict choices and an explicit unvalidated result.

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

This initial adapter materializes complete bounded snapshots and additional projection/comparison structures. Import and full-snapshot comparison inspect all N records and their bytes, including at least O(N) scanning and additional ordered-map/set work. A one-element edit still requires full-snapshot processing; this is not an incremental editor change feed or an O(changed-records) integration. Limits do not bound total process RSS, allocator overhead, native database caches, or elapsed time. There is no qualified million-element adapter throughput or real BIM capacity claim from the existing opaque storage benchmarks.

## Qualification status

The initial tests cover exact raw round trips, unknown metadata/header fields, journal retention, empty tables, binary blob keys, family data, read-only access, source-byte preservation, strict schemas, unsupported versions, malformed IDs, quotas, staging cleanup and no-overwrite publication. Repository tests exercise local history and draft import/export independently of editor integration. Exact executed suite/platform evidence belongs in [implementation status](IMPLEMENTATION.md).

Command-line qualification is tracked with the executed evidence in implementation status. No editor overlay, native editor save hook, semantic merge, network exchange, shared admission, or production storage qualification is implied. The separately recorded model-history corruption blocker and remaining acceptance requirements remain open.
