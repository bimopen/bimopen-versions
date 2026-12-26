<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Experimental offline history exchange

`bimv-exchange` joins complete local-draft history and retains stable branch observations. It supports transferring a bundle by removable media or another transport chosen by the caller. Import adds immutable objects, transaction history and received references; it never advances a local model branch or integrates a model automatically.

This subset requires `RepositoryProfile::LocalDraft` on both sides. It neither upgrades nor accepts signed-authority repository profiles automatically. A recipient can [fetch a prepared artifact over SSH](RESUMABLE-TRANSFER.md#fetch-a-prepared-artifact-over-ssh) before explicit import. SSH access is separate from model origin, authorship and admission. Peer discovery, live synchronization, shared admission and automatic merge remain open. See the [native adapter](BIMOPEN-ADAPTER.md), [local integration](LOCAL-INTEGRATION.md) and [implementation status](IMPLEMENTATION.md) for the separate boundaries.

Local-draft DAG capability is preserved through separately versioned bundle framing and canonical archive payloads. Both source and destination keep the same public base role. A source with DAG capability requires an explicitly upgraded target, even if its current advertised heads happen to be linear; import never performs that migration automatically. Linear-source history can enter a DAG-capable target. All retained model parent edges and unreachable history remain in the union, while catalog revisions themselves remain strictly linear. See [multiple-parent local history](MERGE-DAG.md).

## Stable observations

An `Advertisement` contains a project ID, claimed origin `NodeId`, logical `BranchId`, physical branch name and observed immutable head, which may be empty. The logical branch identity binds the project, origin and name. Its advertisement ID also binds the observed head. Publishing a renamed branch therefore establishes a different logical identity; observing another head produces another advertisement for the same logical branch.

The origin and name are unverified labels. Anyone supplying these inputs can claim them; their hashes do not prove device identity, authorship, ownership, authorization or freshness. Two divergent observations coexist. The catalog does not select an implicit latest head, even when their origin and name match.

The catalog lives on the dedicated `exchange/catalog` branch. Received references use `received/ADVERTISEMENT_ID`, derived from the immutable advertisement ID. The transfer bundle checksum is never used to rename an observation or prefix its references. Forwarding an advertisement preserves all its fields and ID. Repeated exchange of already known observations does not create another catalog version merely because the transport bytes or sender changed.

Local publication does not create a received reference. CLI listing reports `received_ref: null` when that reference is absent. An occupied incoming reference is accepted only when the local catalog already retains the exact mapping and its head matches; equal head bytes alone are insufficient. Collisions fail rather than overwrite an unrelated branch. The implementation namespaces `exchange/` and `received/` cannot be published as ordinary branches.

## Short local walkthrough

Both repositories must already be initialized with the same independently established project/document lineage. Initializing another repository with that project ID is a caller assertion, not proof that two models belong together. Uppercase names below are placeholders for full returned identifiers. Each `TX_*` is a distinct caller-established transaction ID retained before submission.

Initialize the catalog explicitly on each replica:

```sh
bimv exchange init replica-a.bimv --transaction TX_INIT_A
bimv exchange init replica-b.bimv --transaction TX_INIT_B
bimv exchange list replica-a.bimv
bimv exchange list replica-b.bimv
```

Read the catalog heads from the results. After saving a local model version on replica A, publish that exact observation and export a new bundle:

```sh
bimv exchange publish replica-a.bimv --branch main --origin ORIGIN_A --expected-head MODEL_A --expected-catalog-head CATALOG_A --transaction TX_PUBLISH_A
bimv exchange export replica-a.bimv a-to-b.bundle
```

`ORIGIN_A` is a public claimed label. To publish an empty branch, use `--expected-empty` instead of `--expected-head`; one of these guards is required. The branch name defaults to `main`. Preserve the bundle checksum returned by export if checking the exact transported bytes separately is useful.

Import on B with its current catalog head and, optionally, the expected bundle checksum:

```sh
bimv exchange import replica-b.bimv a-to-b.bundle --expected-catalog-head CATALOG_B --expected-bundle BUNDLE_CHECKSUM --transaction TX_IMPORT_B
bimv exchange list replica-b.bimv --limit 100
```

B's existing model branches are unchanged. Inspect the received immutable model head before explicitly creating a local working branch:

```sh
bimv branch replica-b.bimv proposal --from MODEL_A
```

After saving work on `proposal`, publish its observed head with B's current catalog head and export another bundle. Existing observations, including A's, are forwarded unchanged:

```sh
bimv exchange publish replica-b.bimv --branch proposal --origin ORIGIN_B --expected-head MODEL_B --expected-catalog-head UPDATED_CATALOG_B --transaction TX_PUBLISH_B
bimv exchange export replica-b.bimv b-to-a.bundle
bimv exchange import replica-a.bimv b-to-a.bundle --expected-catalog-head UPDATED_CATALOG_A --transaction TX_IMPORT_A
```

The receiving model branch still does not move. For native BIMopen model revisions, compare the retained revision IDs and start a new [local integration workspace](LOCAL-INTEGRATION.md#cli-sequence) using an explicit common base, local `ours` and received `theirs`. Structural-only finalization continues to require `--allow-unvalidated`; exchange supplies neither that choice nor semantic validation.

All CLI results use bounded metadata/counts rather than raw model payloads. `list` defaults to 100 observations, permits 1 through 1,000, and returns `next` for use with `--after`. Pagination is ordered by advertisement ID, not recency. It does not imply a pinned catalog across separate calls: retain/check the returned catalog context if publications occur between pages.

## What the bundle and intake retain

The versioned exchange envelope contains canonical bounded metadata, sorted immutable advertisements and a complete verified local-draft backup payload. `BundleReport` identifies the project, exact transfer checksum, embedded backup snapshot, byte counts, advertisement count and verification result. A checksum detects changed bytes relative to an expected value; a checksum obtained from the same untrusted sender is not authentication.

Intake verifies the same project and supported profile, then joins the source's immutable object and transaction rows. Matching identities must contain identical bytes. Conflicting rows fail the operation. The destination's existing metadata and model branches remain local; remote physical branch names are not installed wholesale. Advertised heads receive stable tracking references, and new observations are committed into the local catalog together with the history/reference intake. A failed fresh intake does not acknowledge a partially joined destination.

This retains full source object/transaction history, including objects outside the advertised model tips. Advertising one branch is not a selective export or a confidentiality filter. Source physical branch mappings are not all reproduced as local branch names. Generic core backups and exchange bundles have different purposes: use backup/restore when reproducing a repository's original local reference layout is required.

Export creates a new destination without overwriting an existing file. Import and export use isolated temporary staging; `--staging-directory` chooses an existing parent directory, otherwise the host temporary directory is used. Preparation cleanup is separate from a storage failure's durability outcome. Retain the exact request and inspect/retry after an uncertain response; do not assume an error proves that no durable result exists.

## Guards, retries and manual initialization

Catalog initialization is explicit. Publish, export, import and list do not create a missing catalog. An occupied non-catalog branch at `exchange/catalog` is refused, and initialization never resets existing content. A failure after creating its empty branch but before committing the header can leave an empty implementation branch for retry.

Publish requires the exact observed model head and catalog head. Import requires the expected catalog head and can additionally require an exact bundle checksum. New requests fail on stale catalog context. Keep the transaction ID, expected heads, labels and exact source bundle before submission so an acknowledged or uncertain request can be repeated without guessing new inputs.

Exact retained publication/import requests can replay after later catalog changes when their original committed transition is still in the validated local catalog history. Reusing a transaction for changed content fails. Forwarding only observations already present can return no new catalog receipt; that is a no-change observation, not a new durable publication. Such no-change requests still require current catalog context. Receipts are unattributed local durability evidence, not signatures, ownership or shared acceptance.

Catalog validation checks canonical typed rows and bounded append-only transition history. Older observations cannot be silently removed or rewritten by a later catalog snapshot. These typed checks alone cannot detect replacement of the entire repository with an older valid copy. New protected native replicas separately retain exact redo and an independent model/history floor for all authoritative writes, including object/transaction intake and catalog changes. An older database inconsistent with surviving independent evidence is quarantined. Replacing both the repository and all newer independent evidence remains undetectable without another anchor; no unseen global freshness is implied.

[Native storage recovery](MODEL-HISTORY-DURABILITY.md) is separate from exchange. Completed-history reconstruction and explicitly confirmed Prepared proposed-state recovery publish a new protected replica without rewriting the source. Prepared recovery through the CLI requires an existing independent host store even for local drafts; it respects known roots, policy floors and exact already-retained host operations, and refuses incompatible policy rather than clearing a barrier. The policy/root store is separate from the model/history floor. Neither layer authenticates an advertisement, selects a shared latest model head or authorizes automatic integration.

## Incremental local pull

Use `bimv exchange pull` when both repository directories are
accessible locally and you want to receive the history of one model
branch. Read the source branch head, then pass that exact revision.

```sh
bimv head source-repository --branch structures
bimv exchange pull source-repository target-repository \
  --branch structures --expected-head "$SOURCE_HEAD"
bimv head target-repository --branch "received/closure/$SOURCE_HEAD"
```

The pull requires two distinct repositories for the same project.
The source uses LocalDraft storage and the target must support
its revision graph. For an event-enabled source, add `--model-only`
to select the model closure explicitly:

```sh
bimv exchange pull source-repository target-repository \
  --branch structures --expected-head "$SOURCE_HEAD" --model-only
```

This checks model transaction identifiers against the event namespaces
on both replicas, including revisions reached through already shared
objects. The model transfer and the local branch stay independent.
Use full-history exchange to preserve reference events, workspaces
and catalogs together with model history.

The command starts from the selected revision and follows native
parents, record trees and blobs. It copies missing objects and their
revision receipts. At an object already present, the walk compares
the bytes and lets the destination verify the shared closure. Links
encoded inside application payloads belong to their separate
protocols. The destination checks the complete selected native
closure, including every merge parent and receipt, in the same
transaction that publishes the received reference.

The received reference is bound to the revision ID. Existing local
model branches stay at their previous heads. A repeat with the same
source head and received revision copies zero objects and retains
the existing reference. A stale source head, mismatched receipt,
occupied received reference or exceeded limit aborts the pull.
The result includes counts for source probes, copied objects and
verified destination objects. The destination still scans the
complete selected closure. The object and byte limits bound the
source traversal and destination verification separately. One
deadline covers the operation. This is local, unattributed
exchange through repository directories.

## Portable incremental bundles

Use these commands to send one model revision through a shared
folder or removable drive. The sender needs its own copy of the
chosen base, and the recipient needs the complete base closure
before importing. The base can be any known model revision,
including a revision on another branch.

```sh
bimv exchange export-delta source-repository changes.gbdelta \
  --branch structures --base "$BASE" --expected-head "$SOURCE_HEAD"
bimv exchange import-delta target-repository changes.gbdelta \
  --expected-checksum "$BUNDLE_CHECKSUM"
bimv head target-repository --branch "received/closure/$SOURCE_HEAD"
```

When the recipient has worked independently and the shared base is
unclear, create an offer on the receiving replica and send the small
offer file to the sender:

```sh
bimv exchange offer-delta target-repository recipient.json --branch structures
bimv exchange export-delta source-repository changes.gbdelta \
  --branch structures --offer recipient.json --expected-head "$SOURCE_HEAD"
```

The offer lists at most 64 recent revision IDs by default, from
the chosen branch tip through all parents. `--limit` accepts 1
through 256. The ancestry walk checks the visited revision envelopes.
Repository opening still performs its native storage checks. The
version-1 JSON object contains
`version`, `project`, `dag` and `candidates`. An offer is a hint
about retained history. Native import still verifies actual possession
and closure of the chosen base.

The sender selects the offered ancestor with the shortest parent-edge
distance from the pinned source head. Ties follow the declared parent
order at each visited revision. The normal delta report includes the
chosen base and graph counters. If no offered ancestor matches,
export leaves no output. The recipient can offer another branch or
a longer prefix, or the sender can use an exact `--base` known to be
present on both replicas. When the recipient offers the selected
source head, export checks its closure once and returns an empty
object difference. The delta and resumable transfer encodings are
identical to those used with an explicit base.

The export prints the checksum and counts. Pass the checksum to
the recipient through a trusted channel if they need to verify
that they received the intended artifact. Without the optional
argument, the importer still checks the embedded checksum.
An export stages the file beside its destination and publishes
it without replacing an existing file.

Version 1 identifies the project, revision graph capability, base
and selected head. The body contains exactly the native objects
reachable from the head and absent from the base, ordered by
content ID. Revision objects carry the transaction ID and request
digest needed to reconstruct their canonical receipts. The
difference can be empty. The format covers native model parents,
record trees and blobs. The same LocalDraft source and destination rules
as local pull apply. For an event-enabled source, add `--model-only`
to `export-delta` with either `--base` or `--offer`. The exporter checks
the source's event namespace while verifying the selected model
closures. Existing delta and resumable manifest encodings are used.
The artifact represents the selected model difference. Full-history
exchange preserves workspaces, catalogs and event evidence.

The importer verifies the base independently, stages objects and
receipts, checks the checksum and verifies the resulting head
closure and exact object difference. It publishes the received
reference in the same transaction. Local branches keep their
heads. Importing the same artifact again with the received
reference intact adds no durable write. Checksums establish
content identity. Author and source identity require a separate
authentication mechanism.

Version 1 uses the eight-byte magic `47 42 44 45 4c 00 01 00`,
a 16-byte project ID, a one-byte graph flag (linear `00` or DAG
`01`), and two 32-byte IDs (base, head). Each object frame
contains tag `01`, a 32-byte object ID, an eight-byte unsigned
big-endian length and the canonical bytes. A `00` terminator
is followed by the 32-byte SHA-256 of all bytes through the
terminator. Extra bytes are invalid. This is a local artifact
format. [Resumable delta transfer](RESUMABLE-TRANSFER.md#resume-a-portable-delta)
retains the verified frames across separate processes. Network
negotiation remains separate work.

Both ends scan the complete base and selected head closures.
The difference walk streams two sorted on-disk verification
indexes. The artifact size is proportional to the missing
objects, while verification time and temporary storage also
depend on the shared history. The byte limit applies separately
to each closure and to the artifact. A single cooperative
deadline covers the operation. Large-model and removable-filesystem
performance for this path is unmeasured.

## Transfer a retained reference event

Use a capsule to carry the evidence for one published rebase to another
event-enabled LocalDraft replica of the same project. The source needs
the retained event transaction used to publish the rebase.

```sh
bimv exchange export-event source-repository publication.gbback \
  --transaction "$EVENT_TRANSACTION"
bimv exchange import-event target-repository publication.gbback \
  --expected-snapshot "$CAPSULE_SNAPSHOT" --expected-event "$EVENT_ID"
```

Export prints the exact capsule checksum and event ID. Obtain those
identities through a trusted channel. The file uses backup version 6
with one event and zero named branches. It includes the complete
immutable closure of the event's original, mapped and workspace
checkpoints, other guarded revisions, and their receipts. The source
verifies the exact capsule with the existing typed publication checks
before publishing it as a new file.

Import verifies the pinned checksum and event ID in private staging
before taking the destination writer lock. It refuses a packet with
objects or receipts outside the selected closure. It checks for
conflicting model and event transactions and compares already retained
bytes. A single atomic write retains the missing dependencies and event.
The target keeps its local branches, including any divergent work.
An exact retry verifies the dependencies already retained and leaves
the durable checkpoint in place.

Use the complete capsule when the recipient may lack the event's
model base. Use full-history exchange when the recipient needs all
branch observations and publication evidence. The event's
correspondence and content checksum are separate from author identity.

### Omit a verified shared base

When the recipient already has a revision in the event's dependency
closure, the sender can exclude that revision's entire native closure:

```sh
bimv exchange export-event source-repository publication.delta \
  --transaction "$EVENT_TRANSACTION" --base "$BASE"
bimv exchange import-event target-repository publication.delta --thin \
  --expected-snapshot "$DELTA_SNAPSHOT" --expected-event "$EVENT_ID"
```

The recipient can also offer revisions from its local branch:

```sh
bimv exchange offer-delta target-repository recipient.json --branch structures
bimv exchange export-event source-repository publication.delta \
  --transaction "$EVENT_TRANSACTION" --offer recipient.json
```

The sender chooses the first offered revision inside the event's
verified closure. It checks membership before writing the capsule and
reports the selected revision as `base`. The same base produces the
same artifact in either mode. If the offer has no matching revision,
export leaves no output. Use a complete capsule when the recipient
has no shared base.

The recipient can also offer revisions from several branches, and the
sender can choose all eligible bases in one export:

```sh
bimv exchange offer-delta target-repository recipient.json \
  --branch structures --branch architecture
bimv exchange export-event source-repository publication.delta \
  --transaction "$EVENT_TRANSACTION" --offer recipient.json --all-offered-bases
```

Every distinct branch head precedes the ancestors in the offer. Set
`--limit` high enough to include every distinct head. Within each
ancestry distance, the search follows the branch order and recorded
parent order. With `--all-offered-bases`, export keeps the eligible
revisions whose closures are not already covered by other eligible
revisions, following every parent edge. One remaining base uses the
single-base encoding. The same selected bases produce identical bytes
whether named explicitly or selected from an offer.

To name multiple shared revisions explicitly, repeat `--base`:

```sh
bimv exchange export-event source-repository publication.delta \
  --transaction "$EVENT_TRANSACTION" --base "$BASE_A" --base "$BASE_B"
```

The exporter sorts the base IDs and omits their combined closure.
An object or receipt shared by several bases is counted once. Each
base must be a revision in the event's verified closure. The
recipient needs all of them. A multiple-base report lists every
required revision in `bases`, while `base` contains its first
canonical entry. The import command stays the same.

For this form, use the exported `snapshot` as the wire checksum.
`complete_snapshot` identifies the canonical capsule after
reconstruction. The exporter refuses a base outside the event's
verified closure. The importer checks the wire checksum, verifies the
local base and merges only disjoint ordered rows. It checks the
reconstructed checksum before the same private typed verification and
atomic intake used by a complete capsule. A missing base prevents
import, and either artifact can be retried against an already retained
event. Both forms can use the [resumable event cache](RESUMABLE-TRANSFER.md#resume-a-reference-event).

The format starts with `GBEVTD01`, a 16-byte project ID, the 32-byte
base, complete capsule checksum and event ID, and two big-endian
64-bit counts for missing objects and receipts. The multiple-base
form uses `GBEVTD02` and replaces the single base field with a
big-endian 16-bit count of 2 through 256 and that many strictly
ordered, distinct 32-byte revision IDs. Both forms then have
ordered object rows, ordered receipt rows and one event row in
v6 backup framing. The last 32 bytes are the SHA-256 of all preceding bytes.
Branches are outside this artifact. The receiver reads the local bases
and writes a complete private archive for verification, so native
limits and temporary disk requirements still cover the full selected
closure.


## Opaque content and evolving native codecs

Exchange treats model and workflow payloads as opaque immutable bytes. It performs core storage/history validation, not native BIM/CAD schema migration, geometry checks, reference repair or adapter normalization. The evolving `.bimopen` codec remains separately versioned in `bimv-bimopen`. The current adapter rejects unsupported native versions/layouts and preserves unknown supported fields; exchanging retained bytes does not expand that adapter's supported versions or qualify their native export.

Model objects, source revisions and workflow decision bytes can all be retained in the imported object history. Imported workflow metadata still names its original workspace and target. A received alias is not automatically a usable renamed integration workspace: typed workflow checks bind those original names and exact context. Exchange does not rewrite that metadata or reconnect its target to a local branch. Create a new local integration from the retained model revision IDs instead of renaming an imported workspace and treating its choices as local authorization.

## Bounds and cost

Import verifies the bundle checksum before restoring its native backup.
It then rereads the bounded backup directly from the same open bundle file
and verifies the embedded snapshot during restore. The private restored
repository is still required. There is no separate payload-sized temporary
backup copy on intake. This removes one payload-sized write and temporary
file; it does not remove either verification pass.

`ExchangeLimits` combines `CatalogLimits`, `MaintenanceLimits`, a bundle-size cap and a metadata-size cap. The default catalog bounds are 10,000 advertisements, 32 MiB of current catalog values and 2,048 bytes per catalog record. They are capacity ceilings, not promised interactive workloads.

| CLI limit | Default |
|---|---:|
| `--max-advertisements` | 10,000 |
| `--max-catalog-bytes` | 32 MiB |
| `--max-catalog-record-bytes` | 2,048 bytes |
| `--max-catalog-history-work` | 100,000 record/revision work units |
| `--max-bundle-bytes` | 8 GiB |
| `--max-metadata-bytes` | 32 MiB |
| `--max-bytes` | 4 GiB |
| `--max-objects` | 10,000,000 |
| `--max-branches` | 100,000 |
| `--max-transactions` | 2,000,000 |
| `--max-revision-edges` | 16,000,000 |
| `--max-object-bytes` | 16 MiB + 4 bytes |
| `--max-scratch-bytes` | 64 MiB |
| `--max-pending-work` | 100,000 |
| `--max-seconds` | 600 |

MiB/GiB use binary units. Maintenance quotas conservatively account for source and destination history plus intake changes before deduplication; a large overlapping transfer can therefore fail even when its eventual distinct union would fit. Bundle framing and payload bounds are checked separately. Scratch quotas, temporary disk usage and object byte limits are not process RSS limits or a physical-disk reservation.

Catalog history auditing charges bounded revision/record work against `CatalogLimits::max_history_work` (`--max-catalog-history-work`). Validation reads one complete current snapshot, then checks append-only history by comparing adjacent revision trees and reading only the previous values of changed catalog rows. Before a new publication or imported catalog transition becomes durable, the core applies its exact draft request in an abort-only transaction, compares the resulting tree with its parent using the same bounded traversal as the audit, and charges the measured tree work, reads and bytes against the remaining history allowances. This avoids estimating future tree cost from the number of changed rows. The preview repeats part of the tree write and comparison, so it adds latency. Encoded objects created by the preview and catalog indexes share `MaintenanceLimits::max_scratch_bytes`; this is logical staging, not process RSS or physical redb page usage. A refusal leaves repository state unchanged. The total tree-work ceiling is 4,096 comparison tasks per configured history-work unit; node reads and bytes have separate depth-derived ceilings. The current snapshot is still bounded by the advertisement and catalog-byte ceilings, and long histories still consume work proportional to their retained revisions and changed rows.

For a still-open repository handle, a one-entry process-local cache can advance after a fresh publication or import only when its prior catalog was audited, the exact append preview succeeded, and the complete prospective alias set was checked. Native write epochs invalidate the prior cache around every commit, including reference-only writes; a repository reopened in a new handle starts with a cold audit. Cache eligibility is checked against the caller's current limits and the existing shared scratch budget. Listing only a few observations does not skip a cold audit. The separate maintenance `max_pending_work` bounds native graph-verifier pending work; it is not the catalog history budget. Catalog validation itself does not scan every model record, but full-history export/intake separately verify and copy the complete bounded source/destination storage involved. These are not incremental transport or production-scale guarantees.

There is no automatic pruning to make a transfer fit. An explicit limit failure preserves the caller's choice to increase a reviewed budget, use backup/restore, or defer the operation. It does not silently omit unknown records, old revisions, observations or transaction history.

## Library entry points and local qualification

The native API exposes `initialize`, `catalog_status`, `publish`, `publish_batch`, `export`, `import` and paginated `list`. Catalog export checks the captured catalog head and tracking aliases against the independently restored backup before publishing the bundle. This permits compatible changes to other branches while refusing a backup whose catalog head or aliases no longer match the captured observations. Requests are `PublishRequest` and `ImportRequest`; statuses/reports carry catalog heads, immutable advertisement identities, transfer verification and intake counts. `branch_identity` and `tracking_ref` provide the published deterministic naming scheme. Portable advertisement identity/validation is separate from native staging, repository I/O and union. The lower-level `write_bundle` and `stage_bundle` functions provide bounded framing and verified staging; `StagedBundle` exposes the project, advertisements, checksum and report while keeping its staged repository private. These primitives do not install received references or initialize a catalog; use the catalog-level import/export workflow for that behavior.

Local CLI tests cover two replicas forwarding observations across repeated exchanges without catalog growth, new branch work, unchanged local model heads, full historical reads, exact retries, occupied aliases even with matching heads, malformed/truncated inputs, checksums, quotas, wrong projects, explicit initialization, bounded pagination and no-overwrite export. A combined native test transfers a BIMopen branch, creates a new local integration, explicitly finalizes an unvalidated candidate and exports native version 2 while preserving unknown header/metadata, blob and family bytes. These tests do not qualify networking, sender authentication, future native formats, hardware power loss or production capacity. See implementation status for final executed suite/platform evidence.

The later [retained-event foundation](RETAINED-REFERENCE-EVENTS.md) defines an additional exchange capability, activated by the later [controlled local rebase lifecycle](CONTROLLED-REBASE.md). `BundleReport.ref_event_audit` accounts for cumulative internal typed verification work; `BundleReport.verification` remains the final complete snapshot observation. Existing profiles without event capability report zero typed event work.


### Publish several local branch observations together

The native Rust API `publish_batch` accepts a nonempty slice of
`BranchObservation` values, one expected catalog head and one transaction
ID. Each observation carries a branch name, origin and expected model
head. Duplicate branch/origin pairs are rejected. The writer checks the
expected model heads inside the same native writer transaction that stores
the new observations in one durable catalog revision. The observations
name immutable revisions, and model branches may advance independently
after publication. A concurrent native write also invalidates the alias
checks for a fresh publication and requires a new attempt.
A fresh refusal leaves the whole catalog unchanged. A retry of the same
transaction can return its historical receipt after verifying the exact
retained transition. An input containing only already-known observations
returns a no-change result when the expected heads still match.
The CLI accepts the observations from a regular JSON file up to 4 MiB.
Every row requires `branch`, `origin` and an explicit `expected_head`.
Use a retained revision ID as a string, or `null` to assert that the
branch is empty. The origin remains a claimed label.

```sh
bimv exchange publish-batch repository --observations observations.json \
  --expected-catalog-head "$CATALOG_HEAD" --transaction "$TRANSACTION"
```

Retry with the same observations, expected catalog head and transaction
ID to recover the original receipt. The single-observation command
remains available as `bimv exchange publish`.

## Resumable local artifacts and native inventory

The [resumable transfer interface](RESUMABLE-TRANSFER.md) adds explicit manifest preparation, private chunk retention, bounded missing-chunk observations and guarded publication. Reopening can reuse verified unchanged chunks from earlier bundle snapshots. This preserves existing bundle bytes and complete-history verification; it does not provide a network connection, sparse native admission or authenticated synchronization.

The separate [pinned native inventory](REPLICA-INVENTORY.md) exposes a completely verified LocalDraft snapshot through ordered descriptors and bounded ranges. Durable navigation checkpoints require a newly captured and fully verified matching inventory after reopening. This is a library foundation, not a replacement for the transfer manifest or a receiver admission proof.

Import reports are prepared before the native intake acknowledgment. A fresh catalog receipt supplies its exact resulting catalog head; retained/no-change paths return the validated captured catalog observation. Concurrent publication can make that observation historical. Returning the report adds no fallible post-ACK catalog read; callers can explicitly query current status afterward.


Local publication checks the prospective advertisement's tracking alias before writing the catalog. A wrong occupied alias refuses without consuming the publication transaction; an exactly matching occupied alias remains a permitted local observation. Incoming import retains its stricter requirement for an existing exact catalog mapping. It checks that the target has not changed between alias inspection and acquiring the native writer, before retaining any incoming objects or references. Initialization and publication, like import, return prepared facts after a fresh native acknowledgment; retained initialization verifies its actual transition, and publication replays additionally require current typed catalog-history proof.

The [paired inventory view](PAIRED-REPLICA-INVENTORY.md) compares two actual verified native snapshots with bounded pages and cumulative scan work. Target-only history is reported, never proposed for deletion, and divergent transaction/event identities remain collision observations. [Explicit cache maintenance](TRANSFER-CACHE-LIFECYCLE.md) retires selected transport metadata and optionally collects only chunks unreferenced by every surviving valid manifest. It does not prune project history or supply sparse native intake, authenticated networking or automatic integration.
