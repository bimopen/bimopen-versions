<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Experimental multiple-parent local model history

Status: experimental local implementation. This common BIM practice has it the explicit native DAG capability, local merge requests and integration workspace profile 3. Local integrated checks for this addition pass as recorded below. Target-runtime and production qualification remain separate. The [four-size DAG measurement](benchmarks/dag-integration-2026-10-23.json) records the synthetic local workload and its explicit limits; it does not establish general model capacity.

## Separate versions and preserved identities

A native repository explicitly enables DAG capability through `Repository::upgrade_merge_dag(MaintenanceLimits)`. Its existing base role remains local draft, authority journal, signed realization or credential lifecycle. The native format marker and guarded storage floor declare the additional capability; table inventories remain those of the base role. Old immutable objects, request fingerprints, transaction receipts and source revision identities are retained. Old readers refuse the new markers instead of silently discarding merge parents.

A new kind-3 merge revision has revision codec profile 2 and two through eight parents. The first parent is the exact destination head against whose tree all preimages and resolved changes are applied. Additional parents are unique, sorted immutable revision IDs, different from the first parent. They retain actual history edges. A zero-change merge still produces a new revision with both histories and the unchanged model root. Ordinary kind-2 revisions and v1 request encodings remain unchanged.

Integration workspace profile 3 is separate from revision codec profile 2 and native capability family v5. Workspace profiles 1 and 2 retain their original formats and linear-result behavior. Their model ancestry checks follow every retained model parent, while their own typed workspace histories remain strictly linear. A generic graph-valid merge revision inserted into a typed workspace or exchange catalog is rejected by the typed history audit.

## Canonical extension boundary

The kind-3 object begins with `47 42 01 03`, followed by unsigned 16-bit big-endian revision profile `2`, project ID (16 bytes), transaction ID (16 bytes), unsigned one-byte parent count, each ordered parent ID (32 bytes), optional model root, request fingerprint (32 bytes), and a UTF-8 message prefixed by its unsigned 64-bit big-endian byte length. The root uses the existing tag-0/tag-1 optional-ID encoding. The message maximum remains 4,096 bytes. The largest valid encoding is 4,464 bytes; a kind-2 revision remains bounded to 4,238 bytes. Unknown profiles/tags, noncanonical parent lists and trailing bytes are refused.

The merge request uses the domain `bimv/local-merge-request/v2` followed by one NUL byte, project ID, transaction ID, length-prefixed branch bytes, mandatory first-parent ID, one-byte additional-parent count and ordered IDs, length-prefixed message, unsigned 64-bit change count and sorted unique changes. Change encodings keep the existing expected-blob optional ID and deletion/replacement framing. Empty merge changes are legal; empty legacy v1 draft requests remain refused. Content and request identities are SHA-256 of their complete respective canonical bytes.

Canonical DAG archives use `BVBACK` plus version byte 5 and NUL, then one base-role tag: 1 local draft, 2 authority journal, 3 signed realization or 4 credential lifecycle. Remaining tables follow that role's existing canonical order. DAG exchange uses separate `GBEXCH` version-2 framing and a matching capability declaration in its canonical header; a recomputed transport checksum cannot make a declared linear payload accept kind-3 revisions.

## Explicit resolved merge publication

`MergeCommitRequest` records the destination branch/transaction, exact first parent, sorted additional parents, explicit changes and message. `prepare_merge_parents` verifies the complete selected parent revision/model closure under independent `MergeParentLimits.graph` and `.closure` allowances. Its private proof belongs to that repository handle and exact parent list. The writer rechecks profile, project, proof association, direct parent objects and destination head inside its guarded transaction. The inherited immutable closure observation is not an assertion that unread descendant bytes cannot later suffer physical damage.

`commit_merge` publishes one merge. `commit_merge_pair` publishes the merge and a distinct linear completion revision atomically, sharing configured change/byte and shape work limits. A failure does not acknowledge either side. Exact retries bind all parents, the normalized merge request, transaction, message and retained revision kind; they return original outcomes without rewinding later heads. A retained outcome does not prove shared admission, authorship or that two separately matching receipts historically originated in one pair.

## Bounded native integration profile 3

`workflow::dag::DagIntegrationSession::open` completely validates one private native baseline. Its start, inspect, resolve and finalize methods reuse that baseline while deriving complete bounded endpoint deltas and validating clean saved state, exact source context, placements, candidate accounting and linear workspace history. The corresponding free functions open a complete baseline for each call.

The plan remains whole-record, document-local integration. It does not infer permanent identity, dependencies or geometry semantics. Finalization explicitly requires `allow_unvalidated`, exact destination/workspace heads, all conflict choices and a valid combined native candidate. It converts the candidate into a domain-separated merge request with first parent ours and additional parent theirs. Distinct source revision identities are required, even when their model trees are equal. The completion stores the actual merge result identity and exact merge-candidate commitment. Payloads move under the original candidate lease; additional fixed parent/domain metadata is precharged before allocation. Logical byte caps are not RSS limits.

The CLI selects this workflow explicitly:

```text
bimv bimopen integrate --dag start ...
bimv bimopen integrate --dag inspect ...
bimv bimopen integrate --dag resolve ...
bimv bimopen integrate --dag finalize ... --allow-unvalidated
```

`--dag` and `--incremental` are mutually exclusive. The default remains complete-snapshot workspace profile 1; `--incremental` remains bounded single-parent workspace profile 2. A capability change retires an already open native session even when its public base role stays local draft; callers must explicitly open a new complete baseline. The early session receipt lookup rechecks the captured capability in its own pinned read; fresh and racing prepared writes recheck it inside the native writer. General historical receipt inspection retains its separate role-only contract. A separate CLI invocation does not preserve an in-process baseline. Native import, complete diff and export remain complete-copy operations.

Enable the capability explicitly on each selected repository:

```text
bimv storage enable-merge-dag project-repository
```

This verifies complete retained content before a guarded format transition. It refuses a changed verification preimage; it does not automatically convert another replica on intake. An already enabled repository returns a health/schema-checked no-op without another complete closure scan. The command accepts the maintenance limits described in [integrity and backups](BACKUP-AND-INTEGRITY.md). No existing user project is converted merely by building or starting the CLI.

## Graph queries and honest display limits

`Repository::is_ancestor`, `merge_bases`, `first_parent_log` and `topological_log` use one pinned read, validate bounded revision bytes/hash/project and return explicit graph work reports. General ancestry and merge bases follow all parents. Criss-cross histories may produce several maximal merge bases; the query does not invent a semantic virtual base. First-parent traversal is an explicitly narrower request.

`bimv bimopen history PATH --dag` performs a complete bounded deterministic all-parent traversal and then truncates its display. `--limit` is a display allowance, not a resumable DAG cursor. The output reports the complete visited revision count and `resumable: false`. `--max-graph-revisions` bounds the graph walk; the remaining graph budgets retain their explicit library defaults. Default linear history refuses merge-kind rather than hiding its additional parents.

`bimv revision PATH REVISION --dag` explicitly displays a bounded envelope, kind and every parent; default revision inspection retains the old linear JSON shape and refuses merge-kind.

Graph revision/edge/work/byte/scratch/deadline allowances are separate from model treap depth and full maintenance limits. Graph defaults are 100,000 revisions, 800,000 edges, 64 MiB encoded revision bytes, 100,000 pending tasks, 4,000,000 work units, 64 MiB logical scratch and a 30-second cooperative graph deadline. Parent preparation also has a complete-closure allowance: default 10,000,000 objects and 4 GiB bytes, with the maintenance deadline covering the entire preparation. These defaults can refuse a larger repository. `DagIntegrationLimits.parents` permits explicit library overrides. The CLI also accepts optional `--max-parent-objects`, `--max-parent-bytes` and `--max-parent-seconds` only on `bimopen integrate --dag finalize`. Omitted flags preserve the defaults: 10,000,000 immutable CAS objects, 4,294,967,296 verified object bytes and a 600-second cooperative complete-parent-preparation deadline. Objects include tree nodes, values and revisions rather than native Element rows; the byte allowance is not database file size. The preparation deadline starts before its graph walk and covers graph plus closure work; it cannot interrupt an operating-system I/O call. These flags change only the three corresponding closure-maintenance fields. The graph's separate 30-second deadline and all other graph, scratch, shape, history, candidate and session caps remain unchanged. Non-DAG use is refused before opening the repository. The four-size measurement includes successful finalization at ten million synthetic native Elements under explicit library overrides, including a parent-closure allowance of 20,010,000 objects and a 16 GiB aggregate-byte allowance. It does not establish availability under the default CLI limits or qualification for arbitrary native models.

Full verification counts every retained parent edge under `MaintenanceLimits.max_revision_edges` (default 16,000,000; CLI `--max-revision-edges`). Complete archives, replica intake and both guarded recovery paths must preserve the declared capability and all parent closure; a linear target must not accept merge objects without explicit capability migration.

## Qualification boundary

At the original DAG implementation checkpoint, the complete workspace recorded 833 passed tests with no failures and eleven ordinary-runner ignores: ten subprocess workers are invoked by their parent fault tests, while the separate native-vault mutation test was previously executed once under explicit authorization and was not repeated. This addition contributes 59 executing cases and one child worker. Coverage includes independent immutable/request vectors, bounded graph queries and differential DAG oracles, both real model parents, zero-change merges, complete native result equivalence, hidden extra-parent typed-history refusal, capability-retirement/replay races, exact and one-below quotas, stale/failed-pair atomicity, migration through all four base roles, archive/intake preservation, and protected recovery/process-boundary outcomes.

The subsequent parent-limit CLI update passes 65 CLI tests with no failures or ignores across thirteen test-suite summaries. That focused result does not replace the 833-test complete-workspace checkpoint. No new performance measurement was run for these options.

Formatting, strict workspace all-target lint, portable core/adapter tests and lint, cached Windows GNU all-target strict lint, Android ARM64 workspace compilation and portable core/adapter WebAssembly compilation pass locally. At the DAG implementation checkpoint, the portable core executed 171 cases: 148 library, eight dossier, six merge-request vector, two graph-differential and seven tree-depth tests. The later [reference-event codec](REFERENCE-EVENT-CODEC.md) adds seven portable vector cases separately. The portable adapter executes 21 cases. Cross-compilation is not target-runtime qualification. The [four-size DAG report](benchmarks/dag-integration-2026-10-23.json), matching signed implementation `b152287`, records one serial process at 100k, 500k, 1M and 10M Elements. Every size completes 101 active and 101 resolved inspections, four complete selected-state payload/count/hash oracles, full-planner/resolved-result equivalence and eight retained parent-edge checks. At 10M, active/resolved median inspection is 15.208/16.284 ms; complete migration and whole fresh finalization take 266.861/274.566 seconds. Finalization includes the actual complete selected-parent proof and atomic merge/completion pair. These results use explicit library limits, a short synthetic history and ordinary OS caches. Existing named benchmark reports retain their earlier signed sources and workload scope. See [implementation status](IMPLEMENTATION.md) for the integrated evidence.

A true merge DAG does not itself implement rebase. The later [controlled local rebase](CONTROLLED-REBASE.md) and [native-record replay](NATIVE-REBASE.md) implement guarded LinearSource subsets with explicit reference-publication receipts. [Local archive transfer](RESUMABLE-TRANSFER.md) separately provides whole-chunk resume. Preserve-merges, signed reapplication, editor delivery, sparse authenticated synchronization, shared review/admission, semantic identity and complete model dependencies remain open. No CPU-parallel engine or production capacity claim follows from this local DAG capability.
