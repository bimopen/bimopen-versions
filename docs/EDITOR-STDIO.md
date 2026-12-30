<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Supervised local editor protocol

An editor can launch `bimv serve-stdio` once for a protected LocalDraft
repository. The child holds the repository lock until it exits and serves
requests sequentially. One background worker can compare retained revisions
while the child continues serving requests. Repeated reads reuse the open
repository. After one complete edit baseline scan, subsequent batches check
and update only the affected records and tree paths through the native
adapter session.

```sh
bimv serve-stdio PROJECT_DIRECTORY --project PROJECT_ID --edit-branch main
```

The parent starts the executable with piped standard input and output and
supplies the expected project ID from its own configuration. The command
allows read requests by default. `--edit-branch` enables editor batches on
one existing branch, `--allow-branch-create` enables creating ordinary
local branches, `--allow-branch-delete` enables guarded deletion of ordinary
local branches, and `--receive-cache` independently enables delta intake.
`--scene-inbox` enables the [host scene handoff](#archive-a-host-generated-scene).
`--web-preview` opens a [read-only local viewer](#preview-the-project-while-editing).
The `received`, `exchange`, `review`, `workflow`, and `rebase` branch
namespaces are reserved. The command uses inherited streams and the local
account's repository permissions. Keep both pipes private to the supervising
process. There is no socket or listener. Other commands that need an open
native repository may return `storage_busy` while this child owns it.

## Export an exact projection to the host

Start the owner with `--projection-outbox PATH` using an existing private
directory separate from the repository. When the greeting advertises
`projection_export`, call `export_projection` with the exact `revision` and
its `declaration` ID. The owner verifies the retained structured records and
writes a complete `BIMVPRJ1` projection as `REVISION.bimvprj` in the outbox
after verification succeeds. The response includes the filename, checksum,
byte and record counts, and `semantically_validated: false`. Rust hosts can
call `EditorClient::export_projection` and pass the receipt's
`expectation()` to `bimv_core::adapter::projection::ProjectionReader`.
The reader checks the declaration, count, exact byte length and checksum
while streaming borrowed records into a host sink. The host stages those
records, enforces address uniqueness and applies them only after the
reader returns success. The host owns the files' lifecycle.

Repeating the export compares an existing file against the regenerated
projection. The owner refuses mismatched files and leaves them in place.
The baseline scan and output limits apply. The synchronous operation remains
available. When `background_projection_export` is advertised, send
`export_projection_start` with the same revision and declaration, then
`export_projection_poll` or `export_projection_cancel` with the returned job.
Poll reports the verified record count and ends with `exported` (including
the projection receipt) or `cancelled`. If cancellation arrives after
publication, the result still reports the completed export. This job uses
the same background slot as opening and save recovery.
Rust hosts can use `background_projection_export_available`,
`start_projection_export`, `poll_projection_export`, and
`cancel_projection_export`. The client checks that the completed receipt
matches the requested revision and declaration and the final record count.

The projection preserves exact record bytes and the original adapter
declaration. It also accepts representation-only structured archives,
including the BIMopen 2027 archive. That capability does not enable
incremental editing of archived data. The portable reader and outbox allow
a bounded envelope large enough for a 64 MiB adapter payload. The
`import-records` command still requires an incremental declaration and
limits each input envelope to 1 MiB by default. Reconstruction and application to an
open BIM document remain host operations.

## Import the first editable version

Before launching `serve-stdio`, the host can import a complete structured
projection into an existing LocalDraft repository and working branch.
Pass the expected project ID independently of the projection and use a
new transaction ID for the first import. A fresh import requires an empty
branch. `bimv init PROJECT_DIRECTORY --project PROJECT_ID` creates a new
repository with an empty `main` branch.

```sh
bimv import-records PROJECT_DIRECTORY --project PROJECT_ID --branch main \
  --transaction TRANSACTION_ID --message "Import initial model records" < projection.bin
```

The host supplies the adapter declaration, including its project, lineage,
identity and any reference schema. The declaration must specify
`ExactRecords` reconstruction and incremental batch support. A Rust host
can produce the canonical envelopes with
`bimv_core::adapter::codec::{encode_declaration, encode_record}`. Send them
on binary stdin using this layout. All integers are unsigned and big-endian.
[Canonical adapter codec source](../crates/bimv-core/src/adapter/codec.rs).

| Field | Encoding |
| --- | --- |
| Stream version | The eight ASCII bytes `BIMVPRJ1`. |
| Adapter declaration | A `u32` byte length followed by the canonical `GBAD` envelope. |
| Model record count | A `u64` count, excluding the declaration. |
| Model records | For each record, a `u32` byte length followed by its canonical `GBAR` envelope. |
| End of stream | EOF immediately after the last envelope, or after the count for an empty model. |

Each `GBAR` envelope has the four ASCII bytes `GBAR`, the `u16` codec
version `1`, then namespace, key and value in that order. Each of those
three fields has a `u64` byte length followed by its exact bytes.

Records may arrive in any order. Duplicate addresses and projected-ID
collisions are refused. BIMopen Versions stages and checks the complete stream before
publishing one revision. The JSON result contains `receipt`, `records`,
`semantically_validated: false` and `shared_admission: false`.
Use `receipt.revision` with `open_edit` if it is still the working tip.

If the reply is lost, retry with the same project, branch, transaction,
message, declaration and address-to-payload map. Record order does not
affect the retry. BIMopen Versions verifies and returns the original receipt with
`replayed: true`, even if later edits have advanced the branch.

The defaults are one million model records (`--max-records`), 512 MiB of
stream bytes including framing (`--max-bytes`), 512 MiB of logical staging
(`--max-staging-bytes`) and a cooperative 600-second budget (`--max-seconds`).
Each encoded envelope defaults to a 1 MiB ceiling. For larger resources
use an explicit `--max-envelope-bytes` bounded by the projection format
(64 MiB plus 8 KiB for framing). Payloads are staged in a
private temporary file; an ordered redb index stores record addresses and
spool references, writing bounded batches instead of retaining a model-sized
in-memory map. The shared logical staging limit accounts for each indexed
row, its key, the active in-memory batch and transient encoded rows during
flush. `--max-bytes` separately bounds the stream and payload spool. These
logical limits do not bound redb's internal cache, file
system overhead or total process RSS. Initial tree construction retains only
its depth-bounded right spine. The host must close the write end of BIMopen Versions's
stdin pipe after sending the last byte so BIMopen Versions can verify EOF. A blocked stdin
read may hold the repository lock beyond the cooperative deadline.

## Submit an edit batch through a private file

A native host may start `serve-stdio` with `--edit-batch-inbox PATH`
and an explicit working branch. Use an existing private directory
separate from the repository. When the greeting reports a non-null
`edit_batch_file_bytes`, write the same JSON object used as the inline
`batch` to `DIGEST.json`, where `DIGEST` is the lowercase hexadecimal
SHA-256 of the entire file. Publish the completed file before sending
`prepare_edit_file` with `digest`. Use the ordinary preparation token and
`commit_edit` request. Retain the exact batch and file until the receipt
is resolved. After reconnecting, `recover_edit_file` with the same digest
returns the same response shape as inline recovery. A Rust host can use
`EditorClient::edit_batch_file_limits` and `write_edit_batch_file` to
stream directly into a temporary file with a bounded buffer. The client
rejects records above the advertised envelope limit before writing JSON.
Use `encode_edit_batch_file` when you need an in-memory copy. Publish the
completed file under `EditBatchFile::filename` before calling
`prepare_edit_file`. Keep the descriptor for `recover_edit_file` after
reconnecting. When the greeting advertises
`background_recover_edit_file`, the host can send
`recover_edit_file_start` with the digest and expected base revision or
call `EditorClient::start_recover_edit_file`. The worker reads the file
and verifies the receipt while the editor can answer independent
requests. Use the existing recovery poll and cancel operations.
The server decodes and hashes bounded file blocks without a separate
whole-file JSON buffer. Decoded records still occupy memory until
preparation or receipt verification finishes. Cancellation is checked
between block reads and cannot interrupt a blocked operating-system read.
The host owns file publication and cleanup.

The current file ceiling is 64 MiB of JSON. The per-record encoded
limit defaults to 1 MiB. The host can set
`--edit-batch-max-envelope-bytes` for this owner up to 16 MiB and read
the effective value in the greeting. The existing logical pending batch
and commit limits, edit validation, exact base, transaction and
declaration checks still apply. The private file path does not change the edit
authority or increase the wire frame limit. A missing, altered or
invalid batch is refused without preparing or committing a replacement.
The host must protect the directory and its ancestors from external
writers. The server reads the batch synchronously under its existing
local editor ownership.

## Framing

Each frame has a four-byte unsigned big-endian byte count followed by one
UTF-8 JSON object. The body must occupy 1 to 8,388,608 bytes. Standard output
contains only frames, while startup and terminal diagnostics go to standard
error. Each write flushes its response. Wait for the greeting before sending a
request and read a response before sending the next. A parent that captures
standard error should drain it independently.

The first frame reports `version: 1`, `event: "ready"`, `project`, `replica`
(the physical replica ID), `edit_branch`, `branch_create`, `branch_delete`,
`received_branch_pages`, `delta_intake`, `cached_delta_pages`,
`structured_integration`, `structured_replay`, `local_branch_integration`, `integration_preview`,
`integration_workspace_pages`, `revision_declarations`,
`guarded_overlay_comparison`, `scene_file_bytes`, `web_preview_url`, `limits`, and
`shared_admission: false`.
Compare both project and replica to the expected identity when reconnecting
after an interrupted edit. Clients can ignore additional greeting fields.

```json
{"version":1,"id":1,"request":{"op":"head","branch":"main"}}
```

IDs are positive, strictly increasing unsigned 64-bit integers in a
connection. Use small consecutive integers for compatibility with clients
that represent numbers as binary64. Content IDs have 64 lowercase hexadecimal
digits. Project, replica, element and transaction IDs have 32. Byte arrays
contain integers from 0 through 255.

When the greeting advertises `try_head`, use the same request shape with
`"op":"try_head"` for latency-sensitive observation. It returns the same
verified live head on success. A held native storage floor returns the
nonterminal error `storage_busy`; the caller can retry on its next poll.
It performs witness and snapshot checks when it acquires the floor, so
filesystem and database latency still apply. The normal `head` operation
waits for the floor.

Replies contain `version`, the same `id`, and `ok`. Success includes
`result`. Failure includes `code`, `error` (a bounded diagnostic for humans),
and `terminal`. Branch preconditions, transaction reuse and work limits are
reported as `head_changed`, `precondition`, `transaction_reused`, and `limit`.
Terminal storage or integrity failures close the connection after reporting
their code if the pipe is still available. Treat `storage_uncertain` as a
recovery condition before continuing. An invalid frame, unknown field,
unsupported version or repeated ID terminates the process with a nonzero
status. Clean EOF between requests closes the child without publishing any
prepared batch. `shutdown` also returns an empty result before exiting.

Standalone CLI failures with a direct or coordinated typed repository
error use the same
classification codes as this protocol. A host should use a known code
such as `missing_branch` or `head_changed` to select a localized message.
Treat the diagnostic `error` string as human-readable fallback text,
not as a machine contract. Other standalone failures may omit the
code. Keep a generic localized fallback for absent and unknown codes.
Coordinated failures may also carry a separate
`coordination.repository_error_code`. A top-level `storage_uncertain`
continues to require recovery even when the underlying diagnostic has a
more specific code. Use the coordination write status when deciding
whether to retry or recover.

## Read and compare

| Operation | Request fields besides `op` | Result |
| --- | --- | --- |
| `head` | `branch` | `head`, null if the existing branch is empty. |
| `branches` | `after`, `limit` | A live page of branch names, heads and kinds. |
| `received_branches` | `after`, `limit` | The same page format, restricted to `received/` references. |
| `try_received_branches` | `after`, `limit` | The same received page without waiting for the storage floor. Requires the `try_received_branch_pages` greeting capability. |
| `history` | `tip`, `offset`, `limit` | A `history` page of revision metadata and every parent ID. |
| `record_history` | `tip`, `element`, `offset`, `scan_limit`, `limit` | A `record_history` page of changes to one exact record identity. |
| `revision_declaration` | `revision` | The exact `revision`, `declaration_id` and `declaration`. Both declaration fields are null if the revision has no generic adapter manifest. |
| `read_value` | `revision`, `element` | `value`, the exact stored record bytes as an array, or null if absent. |
| `read_values` | `revision`, `elements` | An ordered page of selected record bytes and BLOB identities from one exact revision. |
| `compare` | `before`, `after` | `report` and an ordered `changes` array with `element`, `before` and `after` blob IDs. |
| `compare_overlay_start` | `before`, `after`, `declaration_id` | The background comparison job, after checking the exact shared declaration for an overlay. |
| `compare_overlay_selection` | `before`, `after`, `declaration_id`, `elements` | The exact revisions and the changed BLOB identities among the selected projected record IDs. |

For a generic adapter record, the element ID is the canonical address
projection, and the returned bytes are the generic adapter envelope. Rust
hosts can use `bimv_core::adapter::codec` to derive IDs and decode records.
The comparison skips equal subtrees and uses blob IDs without loading
payloads. The value limit is 1 MiB. A comparison can report up to 4,096 changes
within a budget of 100,000 node reads, 16 MiB of encoded node reads, 2,048
pending tasks and 400,000 work units. A limit failure returns an error with no
partial result. Use the native library for larger comparisons.

### Compare in the background

For raw changes in stored record bytes, use `compare` or send
`compare_start` with exact `before` and `after` revision IDs. Use
`compare_overlay_start` to require a checked declaration match before
starting a job for an object overlay.
The greeting advertises this operation through `compare_job_changes`
and `compare_job_page_rows` in `limits`.
The reply includes `job`, `before`, `after` and `state`. The job
ID is the start request ID. The local comparison worker uses a pinned
read of those revisions while the owner continues processing editor
requests and accepting guarded local saves.

Use `compare_poll` with `job`, `offset` and `limit` from 1 through
1,024. Start at offset zero. A `ready` result contains `page` with
`report`, `total_changes`, `offset`, `next_offset` and `changes`.
Use the same job and its continuation until `next_offset` is null.
Each page has the same element and BLOB identity schema as `compare`.

While the job runs, polling reports `running` without a page.
`compare_cancel` with the job ID requests cooperative cancellation
and reports `cancelling` until the worker stops. The terminal state
is `cancelled` if the worker observes cancellation or completes
successfully after the cancellation was accepted. Any partial result
is discarded. A cancel received after completion reports the already
terminal state.
Ordinary worker errors report `failed` with a bounded `failure`
object containing `code` and `error`. Storage integrity failures
use the existing terminal error rules.

The owner holds one job or completed result at a time. Use
`compare_discard` with the job ID after `ready`, `cancelled` or
`failed` to release it. Closing the session cancels and joins the
worker. The comparison allows up to 100,000 changed rows, one million
node reads, 128 MiB of encoded node data, four million work units,
and 30 seconds or the lower configured native duration. An exhausted
budget returns failure with no partial page. Results remain local
read-only observations for the selected revisions.
The Rust client exposes this lifecycle through `start_comparison`,
`poll_comparison`, `cancel_comparison` and `discard_comparison`. It keeps
the job on its originating connection and checks that every page corresponds
to the exact selected revisions and requested offset.
For the standard overlay workflow, `start_checked_overlay` first reads and
verifies the declarations of both revisions. It requires identical
exact-record declarations with an element identity scheme, then asks the
owner to start the guarded comparison.

### Check adapter identity before comparing records

When the greeting advertises `revision_declarations`, send
`revision_declaration` for each exact revision the host intends to compare.
BIMopen Versions checks the requested revision, the selected manifest's content hash
and framing, and the declaration's project. It reads the manifest by its
reserved key. The lookup is read-only and works for generic projections
with or without incremental edit support. It leaves full model verification
to a separate operation.

`declaration_id` is the SHA-256 hash of the canonical declaration bytes.
The `declaration` object contains `project`, `lineage` as an array of bytes,
and `descriptor`. The descriptor and optional `reference_schema` use the
same field names as the Rust types. Enum values use snake_case, such as
`permanent_birth`, `lineage_scoped_reusable`, `representation_only`,
`exact_records` and `not_inspected`. See the [adapter types](../crates/bimv-core/src/adapter/types.rs).

Before matching projected record IDs as the same objects in an overlay,
check that both revisions use a compatible projection, identity scheme
and lineage according to the host adapter. Requiring equal non-null
declaration IDs is a conservative way to require identical declarations.
The Rust client exposes this lookup as `EditorClient::revision_declaration`.
It verifies the requested revision, project and canonical declaration
commitment using the caller's adapter operation context. A positive result
can supply the declaration ID for a guarded comparison.

### Start a guarded overlay comparison

When the greeting advertises `guarded_overlay_comparison`, send
`compare_overlay_start` with the exact `before` and `after` revision IDs
and the `declaration_id` expected at both endpoints. BIMopen Versions checks that both
revisions carry that exact canonical declaration, with `exact_records`
reconstruction and an identity kind other than `representation_only`.
A missing or incompatible declaration returns `invalid` before starting
the job.

Use the existing `compare_poll`, `compare_cancel` and `compare_discard`
requests with the returned job ID. When the result is ready, fetch the
selected record bytes with `read_values`. The guard establishes declared
comparability. The host still interprets identities, checks any reuse of
local IDs, and determines the geometry to draw for each revision.

### Compare an overlay selection

When the host already knows which projected record IDs to inspect, send
`compare_overlay_selection` with the exact `before` and `after` revision
IDs, the expected `declaration_id`, and `elements`. The greeting exposes
`overlay_selection_rows: 256` in `limits`. The request accepts one through
256 IDs. The manifest key is reserved and cannot appear in `elements`.

The operation uses the same declaration guard as `compare_overlay_start`.
It reads the selected record commitments at both revisions in one pinned
native read. It checks the selected tree paths and leaves payload reads
and complete model verification to separate operations. The
result echoes the revision IDs as `before` and `after`. The `changes` array
contains only changed rows with `element`, `before` and `after`. The rows
follow input order, including repeated occurrences of a changed ID. A
null BLOB ID marks absence at that revision. A present record, including
one with an empty payload, has a BLOB ID.

The host chooses the IDs relevant to its viewport or selection. Use the
union of IDs from both revisions to include removals and additions. Use
the full background comparison to discover IDs when that set is unknown.
Fetch payloads for the rows the host will display with `read_values`.
The Rust host client exposes the guarded selection as
`EditorClient::compare_overlay_selection`. It checks the echoed revisions and
the order and consistency of returned changes, including repeated IDs.

### Read selected records for an overlay

After comparing the working revision with an alternate revision, the host
can request the records it needs for the current view or selection. Send
`read_values` with one exact `revision` ID and the requested `elements`.
The greeting exposes `value_page_rows` and `value_page_bytes`. One request
accepts 1 through 256 IDs and returns up to 1 MiB of raw value bytes across
the page. The Rust client exposes this operation as
`EditorClient::read_values` and reports the advertised bounds through
`value_page_limits`. It checks that a successful page is an ordered prefix of
the requested IDs at the exact revision and verifies each returned blob ID
against its bytes before handing the page to the host. Within a pinned
multi-record read, up to 128 decoded tree nodes can be reused. Cache hits
still count toward the node-read limit, and the cache is discarded with
the read. The selected-record comparison shares that cache across its
two revision roots while charging the paths independently. Value bytes
and BLOB commitments are still checked separately.

The reply echoes `revision` and returns `values` in request order. Each row
has `element`, `blob`, and `value`. An absent ID has a null BLOB and value.
A present empty value has a BLOB ID and an empty byte array. Repeated IDs
appear again and count toward the byte allowance. If a value would exceed
the remaining allowance, send the unconsumed suffix starting at the
returned `next_index`, with the same revision. A null index means the
request is complete. A first value larger than the full allowance returns
`limit`.

Fetch removed records from the before revision and added records from the
after revision. To inspect a modified record, fetch it from both. An adapter
can request unchanged dependencies from the same revision as the record it
is evaluating. For a generic projection, decode the returned envelopes
with the adapter contract and use the adapter's identity and reference
rules. The host determines which records represent visible objects and
derives geometry in each branch context. BIMopen Versions returns exact stored bytes
and leaves the edit session in place.

### List and create branches

Send `branches` with `after: null` and a `limit` from 1 through 128.
Each row contains `name`, `head` and `kind`. Kinds are `working` for
ordinary local names, `received` for the received namespace and
`internal` for the other reserved namespaces. The kind describes the
name. A null head marks an empty branch. Use the returned `next_after`
as the exclusive name boundary
for the next page. A null continuation marks the last page. Branch
listings observe live heads independently per page. Start again at
null to refresh names or heads already passed.

When the greeting advertises `received_branch_pages`, use
`received_branches` to list incoming revisions without paging through
working or internal branches. This read is available in read-only launches.
The same limit and continuation rules apply. A non-null cursor must be a
valid `received/` name and can refer to a name that no longer exists.
When `try_received_branch_pages` is advertised, `try_received_branches`
uses the same cursor and verification rules. If a native writer holds
the storage floor, it returns a nonterminal `storage_busy`. Keep the
displayed page and retry the same cursor after the writer releases it.
The Rust client exposes this operation as `try_received_branches`.

With the `branch_create` capability enabled, send `create_branch` with
`name` and the exact retained revision `from`. Success returns
`branch` with `name`, `head` and `created`. A new branch starts at the
supplied revision and shares existing model content. The current
edit branch, baseline and prepared batch stay in place. To begin
editing the new branch, finish the current session and launch the
owner with `--edit-branch NAME` for the new branch.

Reissuing the request after a lost response returns `created: false`
if that branch already points to the requested revision. This is a
current reference observation. If the name is occupied at another
head, the request returns `branch_exists` and preserves the existing
head. The protected native branch write supplies durability.
The Rust client exposes `branches`, `received_branches` and
`create_branch`. It checks page order and continuation boundaries and verifies
the name and starting revision in a successful branch creation response.

With `branch_delete` enabled, send `delete_branch` with the exact branch
name and an explicit `expected_head`. Supply the current revision ID for a
nonempty branch, or JSON `null` only after confirming that the branch is
empty. The field is required; omitting it is malformed. The owner refuses
to delete its configured `edit_branch`. Success returns `branch` with
`name`, `deleted: true` and `history_retained: true`. Only the branch
reference is removed: immutable revisions, objects and transaction history
remain available. This operation is limited to LocalDraft ordinary branch
names; managed namespaces and protected profiles refuse it. A stale head
returns `head_changed` without changing repository state. If a response is
lost, list branches to determine whether deletion completed before retrying;
an absent branch is reported as `branch_missing`. Rust hosts can query
`EditorClient::branch_deletion_available` and call
`EditorClient::delete_branch`. The client checks the returned name and
requires both deletion and history retention in the acknowledgement.

With `merged_branch_delete` enabled, send `delete_merged_branch` with
`name`, `expected_head`, `target` and `expected_target_head` to remove
a nonempty working branch only if the target retains its history. The
ancestry check follows all merge parents, and both observed heads must
still match when the reference is removed. The same branch-deletion
permission and active-branch guard apply. Rust hosts can query
`merged_branch_deletion_available` and call `delete_merged_branch`.


This operation is an additive request and greeting capability in protocol
version 1. Clients must wait for `branch_delete: true` before sending it;
older servers and clients can continue using their existing requests.

### Browse one immutable history

Take the non-null revision ID from `head`, or select an older retained
revision. Send `history` with that exact `tip`, an initial `offset` of zero
and a `limit` from 1 through 128. Each row returns `revision`, ordered
`parents`, `root`, `transaction` and `message`. The graph order places
children before parents, with ascending content ID as the tie-breaker.
Both sides of a merge appear exactly once.

The page includes `total_revisions`, `graph_report` and `next_offset`.
Use the same tip and `next_offset` for the next request. A null continuation
marks the last page. A new branch head can be opened independently of the
old history, including after a reconnect.
The Rust client exposes this operation as `EditorClient::history` and checks
the echoed tip, page boundaries and child-before-parent order within the page.

The first request verifies the reachable revision graph under the native
graph limits. These allow up to 100,000 revisions, 800,000 parent edges,
64 MiB of encoded revision data and 30 seconds of graph work, subject to
the other native graph limits. The editor retains the two most recently
used ordered ID lists, keyed by exact tip. Switching between them reuses
the already verified order. It verifies the metadata for each returned
page in one native read. This is revision metadata evidence for a
LocalDraft repository. Full model closure, semantic validity and user
attribution use separate verification.

### Compare saved histories

If `history_distance` is advertised, send `history_distance` with the
exact `left` and `right` revision IDs. The response counts revisions
reachable only from each tip and those shared by both, following
every parent. Rust hosts can call `EditorClient::history_distance`.
Counts describe history, including merge parents and empty revisions.
The command neither compares model payloads nor updates branches.

### Trace changes to one record

Use the same immutable tip and revision order as `history`, and
provide the record's `element` ID. Begin at offset zero. Set
`scan_limit` between 1 and 1,024 revisions and `limit` between 1
and 128 changed rows. Continue with `next_offset` even when the
current page's `rows` array is empty. A null continuation marks the
end of the selected graph.

Each changed row contains the exact `revision`, resulting `value`
BLOB identity, and ordered `edges`. An edge has its `parent`,
`before` BLOB identity and `change` classification. The classifications
are `added`, `modified`, `removed` and `unchanged`. A root revision is
compared with the empty model using a null parent. A merge contributes
a row when the value differs from at least one parent. Its row includes
every parent, including a parent from which the value was inherited.
A null value identifies an absent record.

The owner reuses the verified topological order. Each page checks the
selected revision envelopes and their needed parents in one pinned
native read. It resolves record identities through bounded tree paths
and memoizes the exact lookup result from up to 4,096 verified tree
nodes within the page. Shared path suffixes reuse the cached result.
They still count toward the logical path depth and page work limits.
The page reports `scanned`, `revision_reads`, `node_reads` for actual
node reads and `tree_steps` for logical path steps. It allows up to one
million tree steps and one 30-second cooperative time budget across graph
selection and record scanning.
To see the actual bytes, call `read_value` with the revision and element.
Rust hosts can call `EditorClient::record_history_limits` and
`EditorClient::record_history`. The client checks the selected tip and
record, cursor progress and the classification of every returned edge.
These observations follow exact projected IDs and BLOB identities.
Property-level lineage across adapter or identity changes remains a
separate contract.

## Receive remote history during an edit

Start the editor process with `--receive-cache CACHE` to allow delta
intake from one private cache outside the repository. The cache may be created
later by the transfer process. The greeting advertises `delta_intake` and
`cached_delta_pages` when that flag is set.

1. Request `{"op":"offer_delta","branches":["main"],"limit":64}` and
   save the `result.offer` object by itself as JSON. The offer contains a
   bounded list of revision IDs derived from the named branches and their
   history. A previously received reference can be included alongside the
   working branch to offer a newer common base. At most 256 candidates and
   256 branch names are allowed. An offer contains hints and cannot prove
   that a revision is available or grant access to the project. Rust hosts
   can call `EditorClient::offer_delta_bases` when `delta_offers` is
   advertised and serialize the returned offer directly.
2. Run the following command as a separate process against the configured
   SSH subsystem. It reads the offer file and writes cache chunks while the
   editor continues to own and use the repository.

   ```sh
   bimv exchange transfer fetch-offered-delta-ssh HOST OFFER.json CACHE
   ```

   An interrupted transfer can be resumed with `--resume MANIFEST_ID` using
   the original offer. The retained base, project and optional
   `--expected-head` must match the cached selection. The original manifest
   remains pinned even if the remote branch advances. If all chunks are
   already cached, an explicit resume rechecks their content and returns the
   pinned download report locally. It still requires native intake by the
   editor and does not require the remote host to be reachable.
3. Once `transport_complete` is true, send `import_delta` with `transfer`
   from the download's `transfer_id` and `checksum` from
   `bundle_checksum`. The response's `delta` contains the exact received
   revision, `received_ref`, verification report and insertion counts.
   Repeating the same import retains the same reference. A complete
   transfer must pass native closure verification against a retained local
   base before it can be used by the editor.

For repeated fetches, run
`bimv exchange transfer watch-offered-ssh HOST OFFER.json CACHE` with the same
editor-generated offer and private cache. The watcher emits one JSON line per
pass, with `cached`, `partial` or `head_in_offer` on successful passes. Import a
complete transfer through the editor, then regenerate the offer including the
applicable received branch and replace the old offer file atomically. The
watcher reloads the offer between transfers and uses the original offer to
finish a partial transfer. It stops if the offer's project changes. An explicit
`--resume` can recover a reported partial transfer after restarting the
watcher, provided the supplied offer still includes the pinned base.
The watcher has a bounded retry delay for interruptions and cache contention
and never opens the receiving repository.

A Linux integration test drives the watcher and the real stream server
through local subprocess pipes. It receives part of a pinned delta, advances
the source branch, saves a local edit and replaces the offer with one that
omits the original base. The next pass finishes the pinned delta. After the
editor imports it and offers that received revision, a further pass selects
the advanced source tip on the new base. The local working head remains at
its own save. This test exercises the stream and process handoff; network
and SSH deployment remain separate.

Before deciding how to apply a received revision, the host can use
`preview_received_update` with its exact `working_head` and `received_head`.
The owner checks that the working head still matches and that the other
revision has a retained delta receipt. The response includes all-parent
history distance, exact adapter-declaration equality, and whether an edit
token is already prepared. The Rust client exposes this through
`EditorClient::preview_received_update`. A zero `left_only` with positive
`right_only` means the working revision is an ancestor. This is a topology
observation for the selected revisions and does not apply the update or
verify unsaved host-side changes. Integration remains an explicit decision.

A Linux test imports two successive revisions from a separate replica while
the recipient remains at their common base. The Rust client previews the
received head, starts integration with the working revision as the base, and
explicitly finalizes the conflict-free draft. The resulting revision has the
exact model record root of the received head and retains both parents. The
received reference stays in place. After restarting the owner, the same
finalization identifiers recover the original receipt. This path records
the integration as a separate merge revision.

An event-enabled draft replica with a receive cache advertises
`ref_event_intake`. A host can retain one complete cached reference-event
transfer by sending `import_ref_event` with its exact `transfer` manifest
ID, `checksum` and `event` ID. The `received` response identifies the
retained capsule, including its transaction and whether intake replayed an
existing receipt. The response also carries the verified `transfer` and
`checksum`. For a thin transfer this checksum differs from the reconstructed
capsule's `snapshot`. Rust hosts can use `EditorClient::ref_event_intake` and
`EditorClient::import_cached_ref_event`. Intake verifies the selected event
and its closure. It
preserves working branches and any prepared local edit. A thin event also
requires its declared local bases. This operation concerns one explicitly
selected event; it does not establish that the source's event history is
complete or that its origin is authenticated.

With `cached_ref_event_pages`, request `cached_ref_events` with `after`
(null for the first page) and a `limit` from 1 to 100. Each row for the
editor's project supplies `id`, `checksum` and `ref_event` for intake, along
with observed chunk counts and readiness. Pass the page's `next` as the
exclusive cursor until it is null. A restarted editor can recover those
identifiers from the cache even when the transfer process lost its reply.
The Rust client exposes `cached_ref_event_pages_available` and
`cached_ref_events`. Each page makes a fresh, synchronous bounded scan.
The existing model-delta listing continues to select only model deltas.

To receive a prepared event over SSH, use
`bimv exchange transfer fetch-ssh HOST CACHE --expected-manifest TRANSFER_ID`
with the same private cache and a [fixed, read-only endpoint](RESUMABLE-TRANSFER.md#fetch-a-prepared-artifact-over-ssh).
Repeat with the same manifest ID to resume. After the cache reports
transport completion, call `import_ref_event` explicitly. The Linux
editor integration test uses separate `exchange transfer serve` processes
with this same bounded stream protocol to fetch one chunk, reconnect and
fetch the remainder while a local edit is prepared. It also downloads a
thin event through the stream and recovers its identifiers after restarting
the editor. That test drives the subprocess pipes directly; SSH login and
deployment are outside its scope.

The `retained_ref_event_pages` capability enables `retained_ref_events`
with `limit` from 1 to 64 and `after` set to null or an exclusive
transaction ID. The response provides `events` and an optional `next`
cursor. Entries name the event and the historical source branch with its
before and after states. These states belong to the recorded operation and
can differ from the recipient's current branch head. The Rust host can call
`EditorClient::retained_ref_events` even when the editor has no receive
cache. Each call observes the local event table in one read, checking
framing and namespace; it provides no remote completeness claim or fresh
closure audit.

Use `{"op":"cached_deltas","after":null,"limit":32}` to rediscover
downloads in the configured cache, including after restarting the editor or
losing the download process's response. Pages contain `result.cache.transfers`
with `id`, `checksum`, `delta_head` and `transport_complete` for each model
delta belonging to the editor's project. Use `id` as `transfer` for
`import_delta`. Pass `result.cache.next` as the exclusive `after` cursor
until it is null. The page limit is 1 through 100. The cache can change
between pages. Each page checks the whole bounded cache synchronously,
including the hashes of retained chunks, under a nonblocking cache lock.
An active transfer can return `storage_busy`. The discovery work budget
can reject a cache even when the page would contain few results. Rust hosts can
call `EditorClient::cached_deltas` when `cached_delta_pages_available`
returns true.

With the `background_cached_delta_pages` capability, send
`{"op":"cached_deltas_start","after":null,"limit":32}` and keep the returned
`job`. Poll `{"op":"cached_deltas_status","job":JOB}` while using the editor.
The state is `running`, `ready` with the same `cache` report, or `failed`
with `code` and `error`. One job per connection can run at a time. A new
job replaces the previous completed result. The background job uses the
same verified snapshot and holds the same nonblocking cache lock as the
synchronous request. Other cache operations can receive `storage_busy`
while it runs. The repository stays available for independent requests.
With `cancel_cached_delta_pages` advertised, send
`{"op":"cached_deltas_cancel","job":JOB}` to stop an active observation.
Poll through `cancelling` until the worker returns `cancelled` and releases
its slot. If the result was already complete, the owner returns the existing
terminal state. Cancellation is cooperative during directory scans and
hashing. It yields no partial page and removes no cached artifacts. Closing
the editor also requests cancellation and waits for the worker to stop.
Rust hosts can call `EditorClient::start_cached_delta_page`,
`cached_delta_status` and, when available, `cancel_cached_delta_page`.
The client validates the job ID, project, chunk counts and page boundaries.
If `cached_delta_observation_pages` is advertised, continue paging the
same completed scan with `cached_deltas_page` and fields `job`, `after`
and `limit`, or `EditorClient::cached_delta_page`. The owner retains one
verified observation and releases the cache lock before paging. The result
describes the original scan. Start another scan to see changes made to the
cache since then. A new job or connection discards the old observation.

With `background_delta_preparation`, a supervising host can send
`prepare_delta_start` with the complete cached row's `transfer` ID,
`checksum` and expected head as `revision`. This shares the background
worker used by baseline opening, recovery and projection export.
Use `prepare_delta_poll` with its `job` to collect `delta_ready`, or
`prepare_delta_cancel` followed by polling to discard the result.
Cancellation is checked between assembly and verification blocks. The
initial cache open and any individual filesystem call may still finish
before the worker reports cancellation. A cancelled assembly does not
remove received chunks.
Preparation releases the cache lock and does not create a repository
reference. One collected delta is held until `import_prepared_delta`
or `discard_prepared_delta` with the same job. The original duration
budget still applies. Import verifies the delta again during atomic
native intake. If the import reply is lost, reconcile with the
original transfer and checksum using the ordinary `import_delta`.

With `background_delta_import`, a host can explicitly consume the
collected preparation job through `import_prepared_delta_start`.
This returns a new job. Poll `import_prepared_delta_poll` until
`delta_imported` returns the ordinary `delta` receipt. During the
native transaction, the editor can answer head, branch and selected
value reads. The editor refuses other requests until the host collects the outcome,
including commit requests for an already prepared edit. The write job
does not support cancellation after acceptance. Shutdown closes the
connection and joins the worker; it is not an import receipt. If the
connection ends before the receipt arrives, the host reconciles the
outcome from the original cached transfer when it reconnects. Rust hosts can
query `EditorClient::background_delta_import_available`, call
`start_prepared_delta_import` with the collected preparation job and
call `poll_prepared_delta_import` with the returned import job. The
client checks the receipt against the original cache row before
returning it. A running poll observes only the worker state and does
not need to wait for the storage floor lock. Collection of a successful
receipt still checks storage health. If an edit branch is configured,
the start response includes `working_head_before_import` with its exact
committed name and head observed before the job started. Rust hosts can
retain it using `working_head_before_delta_import` while the job runs.
This observation does not include newly received references. Ordinary
head and record reads still use the repository and can wait for its
durability transition.
Rust hosts can discover this capability through
`EditorClient::background_delta_preparation_available` and use
`start_delta_preparation`, `poll_delta_preparation` and
`cancel_delta_preparation`, then `import_prepared_delta` or
`discard_prepared_delta`. Keep the original cache row for receipt recovery
through `import_cached_delta` after an unknown outcome.

Use `EditorClient::import_cached_delta` with a complete row to acquire the
revision and validate its receipt. A lost reply can be reconciled by
reconnecting and submitting the same artifact again.

The import runs synchronously under the editor's native owner and uses
its configured transfer and maintenance limits. These are listed under
**Remote intake limits** and **Repository maintenance limits** in the
command help. Transport time stays
outside the editor connection. A busy or incomplete cache is retryable.
Damage detected during cache verification is reported as an input error and
the edit session stays open. Native storage or integrity failures still use
the terminal error rules. A successful import only retains
`received/closure/HEAD`. The working branch and any prepared edit stay in
place. `received_branches` rediscovers retained revisions after restart.
Integration requires a separate action. An SSH connection verifies
the configured transport peer. The retained model revision is a local draft
with no claim of user attribution or shared admission.

## Integrate a revision

The greeting advertises `structured_integration` when the repository has
explicit local merge DAG capability and the process has an `--edit-branch`.
Integration uses the same persistent workspace and guarded writer as the
[structured workflow commands](STRUCTURED-WORKFLOW-CLI.md). The selected
revisions must share an identity-bearing structured adapter declaration.

Send an `integration` request with a nested `command` object. Each
response contains `result.integration` and `result.edit_session_closed`.

| `command.action` | Additional command fields | Effect |
| --- | --- | --- |
| `start` | `operation`, `ours`, `theirs`, `transaction`, optional `base` | Select the merge base, pin the exact working and received revisions, and create the workspace under `workflow/editor/OPERATION`. |
| `start_local` | `source_branch`, `operation`, `ours`, `theirs`, `transaction`, optional `base` | Select the merge base, pin the exact tips of two local working branches, and create the same kind of workspace. |
| `status` | `workspace` | Inspect the exact active or terminal checkpoint, its endpoints and choices. |
| `conflicts` | `workspace`, `offset`, `limit` | Count conflicts and list up to 100 in projected record order using the verified affected records. |
| `preview` | `workspace`, `offset`, `limit` | Count and page the predicted record effects, including automatic changes, retained choices and unresolved conflicts. |
| `resolve` | `workspace`, `namespace_hex`, `key_hex`, `choice`, `transaction` | Retain one explicit whole-record choice and advance the workspace checkpoint. |
| `finish` | `workspace`, `model_transaction`, `workspace_transaction`, `message`, `allow_unvalidated` | Atomically write the merge revision with both parents and finalize the workspace. |
| `cancel` | `workspace`, `transaction` | Close the workspace and retain the choices and both model branches. |

`operation` is a fresh 32-digit lowercase hexadecimal workflow ID.
With no `base`, the editor requires a unique common merge base. For
multiple candidates it reports their count and up to eight revision IDs.
If the greeting advertises `explicit_integration_base`, pass the chosen
common ancestor as `base`. Hosts using Rust can call
`start_received_integration_with_base` or `start_local_integration_with_base`
with `IntegrationEndpoints`. Keep the selected base for exact retries.
The service verifies shared ancestry and all three adapter declarations
before writing a new workspace.

To populate a picker without parsing errors, use `merge_bases` when the
greeting advertises it. Supply the immutable `left` and `right` revision
IDs, `limit` from 1 through 64 and optional exclusive `after`. The
response returns those endpoints, `total_bases`, ordered `bases`,
`next_after` and `graph_report`. Continue with the same endpoints and
`next_after` until it is null. The editor retains one verified candidate
set for the most recently queried pair, with at most 128 KiB of candidate
IDs. Larger sets are computed on each page. The graph report describes the
observation, including when a later page reuses it. Rust hosts can call `EditorClient::merge_bases`.

### Integrate a received revision

Use `start` with the selected received revision as `theirs`. The source is
the exact `received/closure/THEIRS` reference. Rust hosts can call
`EditorClient::start_received_integration` and inspect the resulting
checkpoint using `EditorClient::integration_preview`. Use
`EditorClient::resolve_integration` to retain each explicit whole-record
choice, using the newly returned checkpoint for the next operation.
`EditorClient::finalize_integration` requires explicit acceptance of the
absence of semantic validation. Keep the two transaction IDs, original
checkpoint and message to retry after an uncertain response.
`EditorClient::cancel_integration` closes the workspace and retains its
recorded choices. After restarting, Rust hosts can page through
`EditorClient::integration_workspaces` and inspect a saved checkpoint with
`EditorClient::integration_status`. Continue even if a page contains no
workspaces when it has a continuation cursor.

### Integrate another local branch

The greeting advertises `local_branch_integration` under the same conditions
as `structured_integration`. Use `branches` to select another ordinary
working branch. Send its name as `source_branch`, its observed head as
`theirs`, and the observed head of the configured `--edit-branch` as `ours`.
Fresh `start_local` checks both names against those exact revisions. It
writes the workspace while both model branches stay at their current heads.

Keep the same source name, revision IDs, operation ID and transaction ID
to retry an interrupted start. An exact retry returns the original genesis
and start receipt even if either branch has since advanced. Both heads
must still match to record a fresh choice or finish. You can inspect or
cancel the old workspace, then start a new operation with the current tips.
Rust hosts can test `EditorClient::local_branch_integration_available`
and call `EditorClient::start_local_integration`. Preview, resolution,
finalization and cancellation reuse the same client operations as a
received integration.

### Rediscover integration workspaces

When the greeting advertises `integration_workspace_pages`, send
`integration_workspaces` with `after: null` and a `limit` from 1 through
16. The greeting exposes this maximum as `integration_workspace_page_refs`
in `limits`. The capability requires a configured edit branch and the
local merge DAG, under the same conditions as `structured_integration`.

The result contains `workspaces` and `next_after`. Each workspace has the
same fields as the `integration` action `status`, including `genesis` and
`checkpoint`. Active, finalized and cancelled workspaces are eligible.
The host can use the returned IDs to inspect a specific checkpoint or
resume an active integration. An active workspace can still be discovered
after a model branch advances. Fresh choices and finalization continue to
require the original branch tips.

Each page examines at most `limit` references in workspace-name order
under `workflow/editor/`. Names without a canonical operation ID and empty
references are skipped. BIMopen Versions filters candidates by the configured target
branch before auditing their workspace history. Discovery reads
workspace metadata and history without scanning model records. The page
shares one workspace audit budget. On `limit`, try a smaller page or
raise the relevant maintenance limit for a long workspace history.
Pass `next_after` as the exclusive workspace branch name for the next
page. The cursor advances after the last scanned reference, so continue
even if `workspaces` is empty. A null `next_after` marks the end. Each
page observes the live workspace references at the time of that request.

### Inspect, resolve and finish

The `workspace` object carries `genesis` and `checkpoint` from the
previous successful response. Keep the original predecessor and request
inputs for exact retry after an interrupted response.

Start conflict paging at offset zero and reuse `next_offset` on the
same checkpoint until it is null. A limit of zero requests counts only.
Use each conflict's `element` and the endpoint revisions to call
`read_value`. The choice object has a `take` field with one of `base`,
`ours`, `theirs`, `delete` or `edited`. The edited choice also has a
`value` byte array, up to 1 MiB. An empty edited value is a present record.

If the greeting advertises `integration_preview`, use the same paging
convention for the [workflow preview](STRUCTURED-WORKFLOW-CLI.md#preview-the-current-result).
Each row includes the projected element ID and the before and predicted
record identities. Preview leaves the prepared edit and working revision
in place.

Finish requires `allow_unvalidated: true` and an empty prepared edit slot.
Review and resolution can proceed with a prepared local edit. The existing
workspace guards check the exact model and workspace heads at finalization.
A fresh successful merge closes any open incremental edit baseline. The
host can load the merged revision and call `open_edit` at that head.
An exact retained retry verifies the original model and workspace
requests using the affected records and preserves any newer edit
baseline. All responses report local draft evidence and
`semantically_validated: false`.

The native verification and planning run synchronously. Preview and
conflict listing verify the declarations and affected records in a
pinned read and skip identical subtrees. Both report
`verification_scope: "affected-records"`. Saving a choice checks the
selected conflict at the three immutable endpoints and repeats the
reference guards before updating the workspace. Finalization verifies the
three immutable models under the launch baseline limits. The owner can
reuse checked endpoint summaries for the same workspace genesis, context
and step. A different selection, fresh merge, storage read
failure or process restart requires a new model opening. Fresh finalization
still verifies the selected parent closure and checks the live references
before the atomic write. The repository maintenance limits separately bound
native audits and finalization.

## Replay a linear revision range

When `structured_replay` is true, the editor can drive the guarded W-01
LinearReplay lifecycle. Send `replay` with a nested `command`; the result is
`result.replay` plus `result.edit_session_closed`. Replay always uses the
configured `--edit-branch` as its source branch. It never updates the selected
onto branch. The source range and onto revision must have matching structured
adapter declarations.

| `command.action` | Additional fields | Effect |
| --- | --- | --- |
| `start` | `operation`, `boundary`, `source_tip`, `onto`, optional `onto_branch`, `transaction` | Select the exact linear source range and create a workspace under `workflow/editor-replay/OPERATION`. `onto_branch`, when provided, must be another ordinary working or received branch and is guarded at `onto`. |
| `status` | `workspace` | Inspect an exact active, ready or terminal replay checkpoint. |
| `conflicts` | `workspace`, `offset`, `limit` | Page conflicts for the current replay step. |
| `preview` | `workspace`, `offset`, `limit` | Preview the current step and retained choices. |
| `resolve` | `workspace`, `namespace_hex`, `key_hex`, `take`, `transaction` | Retain a whole-record choice for the current step. `take` is `base`, `ours`, `theirs`, `delete` or `edited` with a byte-array `value`. |
| `finish` | `workspace`, `model_transaction`, `workspace_transaction`, `message`, `allow_unvalidated` | Apply or skip the current checked step and advance the replay. |
| `publish` | `workspace`, `event_transaction`, `workspace_transaction`, `allow_unvalidated` | Atomically update the configured source branch from a Ready replay and retain the original path. |
| `cancel` | `workspace`, `transaction` | Close an Active or Ready replay without changing model branches. |

Retain the returned `genesis` and `checkpoint` to reopen a workspace after a
connection restart. Start and every transition are guarded by exact refs and
idempotent transaction receipts. Apply, Skip and publication require
`allow_unvalidated: true`; this records the explicit local choice and does
not claim semantic validation. A prepared editor batch must be committed or
discarded before advancing or publishing replay. Applying a step only
updates the candidate and workspace. Fresh publication closes an open
edit baseline on the working branch so the host can reload the published
revision. An exact publication retry preserves a newer open baseline.
The replay workspace uses a separate namespace. If
`replay_workspace_pages` is advertised, `replay_workspaces` lists saved
rebase workspaces for the configured source branch. Send the previous
`next_after` cursor and a limit from 1 through 16. Continue with the
returned cursor even after an empty page. The listing verifies workflow
metadata and retained choices.

Rust hosts can prepare the range with `EditorClient::start_replay`, inspect
the exact checkpoint with `replay_status` and `replay_preview`, and record
choices with `resolve_replay`. Use `advance_replay` for each step and call
`publish_replay` on the ready checkpoint only after confirmation. The
publication result supplies the mapped working tip and whether the edit
baseline closed. `cancel_replay` closes the workspace without moving the
working branch. Replay rows and exact status replies report the
`source_branch`. The Rust client checks it against its configured branch
when present. Older owners may omit the field.
After a restart, `EditorClient::replay_workspaces` can
recover the current checkpoint even if the previous response was lost.

When `workflow_conflict_values` is advertised, the host may read one
conflict using the `conflict_values` integration or replay action and
its exact workspace, namespace and key. Each present raw alternative
reports its byte length and includes exact hex up to 64 KiB. Absent
values are null. The Rust client exposes `integration_conflict_values`
and `replay_conflict_values`, both bound to a row from the corresponding
conflict list. The client verifies inline payloads against the exact
projected record commitments in that row. Omitted payloads remain
size reports. The request keeps the workspace and edit baseline in place.

For a conflict-only list, use `EditorClient::integration_conflicts` or
`EditorClient::replay_conflicts` with the exact current checkpoint. These
operations page conflict records and report total and unresolved counts.
A zero limit returns counts only. The client can submit a selected row
with `resolve_integration_conflict` or `resolve_replay_conflict`.

## Revert a local revision

Send `revert_preview` with a `selection` object containing `revision`
and `expected_head`. For a merge, include the one-based `mainline`
parent. The reply contains a `plan` with the exact selected parent and
changed record identities. Each record is marked `apply`,
`already_restored` or `conflict`. The preview can inspect a retained
historical head and writes no references.

To confirm, send `revert_apply` with the same `selection`, a
`transaction` ID, optional `message`, and
`allow_unvalidated: true`. The owner targets its authorized
`--edit-branch`. Finish or discard a prepared editor batch before
applying. The same checked preview can be reused under the open
repository. The native writer still verifies the format, live branch
head and affected record preimages. Conflicts or a stale head leave the
branch unchanged.

A fresh success appends a compensating revision, retains unrelated
later edits and returns a durable `receipt` with
`semantically_validated: false`. If an incremental edit baseline was
open, the reply reports `edit_session_closed: true`. Reload the resulting
revision before reopening an edit baseline. For a lost response, retry
the exact selection, transaction and message, including after a reconnect.
Retained success returns the original receipt and preserves newer work
and any newer edit baseline. Rust hosts can query
`EditorClient::local_revert_available`, then use `preview_revert` and
`apply_revert` with that exact selection. Earlier owners without the
`local_revert` capability remain usable for other operations.

## Preview the project while editing

Pass `--web-preview` to open a loopback-only browser view that shares
the editor's repository handle. The greeting supplies the private
`web_preview_url`. It is null when preview is disabled. Read it through the
private pipe and treat its fragment as a session credential. The Rust client
checks that the URL has the expected IPv4 loopback address, port and token
format before exposing it through `web_preview_url()`.

The viewer can inspect branches, read history and reviews, and open or
compare archived scenes. Browser requests are read-only in this mode.
Refresh the branch list after a save to select the new head. The revision
currently open in the viewer stays pinned. Scenes attached by the host
become available as soon as the attachment is acknowledged. The preview
does not launch a separate BIMopen Versions repository owner. The URL expires when the
supervised process exits, including after `shutdown` or clean pipe EOF.

## Archive a host-generated scene

Start the child with `--scene-inbox DIRECTORY` to attach presentation scenes
while it owns the project. Provide a pre-existing, account-private producer
directory with trusted parents outside the repository. On Unix its group and
other permission bits must be clear. On Windows the host must set suitable
access controls. The greeting advertises `scene_file_bytes` as 33,554,432
with the inbox enabled. Treat a null or missing field as unavailable.

After a successful save, use the revision in the save receipt. A host opening
an older version uses that exact retained revision. The host generates a
complete GBSC file for the chosen revision as described in the
[viewer format](WEB-MODEL-VIEWER.md). An intentionally partial scene still
needs valid framing and explicit coverage. Compute SHA-256 over the full
GBSC file, then publish the complete file under the name
`<lowercase-sha256>.gbsc` in the inbox. Write to a temporary file before
renaming when producing a file directly there.

| Operation | Request fields besides `op` | Result |
| --- | --- | --- |
| `scene_status` | `revision` | `revision`, `available`, `scene_bytes` |
| `attach_scene` | `revision`, `digest` | The same fields for the archived scene |

The request carries the digest as a content ID. BIMopen Versions selects the file in the
configured directory and checks its byte limit, digest, complete scene data,
project, exact revision and retained adapter declaration before archiving.
`scene_status` reports `available: false` and `scene_bytes: null` for
a retained revision with no archived scene. An invalid scene produces a
nonterminal input error. A model storage or integrity failure retains its
ordinary terminal handling.

Model save and scene attachment have separate acknowledgments. If the scene
reply is lost, keep the same input and retry attachment with the same revision
and digest after reconnecting, or query the revision's scene status if only
availability is needed. A different scene for the same revision is refused.
After acknowledgment, the host may remove the inbox file. BIMopen Versions leaves the
inbox untouched and uses the same scene archive as the local WebUI. The
handoff leaves the current edit and prepared batch in place and runs
synchronously. Call it from the host's background worker.

The Rust editor client exposes these operations as `scene_file_limit`,
`scene_status` and `attach_scene`. An enabled inbox also advertises
`preview_scene_file_bytes` as 2,097,152. After checking that field, send
`"level":"preview"` with either operation to select the optional coarse
scene. The corresponding Rust methods are `preview_scene_file_limit`,
`preview_scene_status` and `attach_preview_scene`. Omitting `level` selects
detail. The two levels have independent archive entries and acknowledgments.
Scene generation and its timing remain host responsibilities.

### Attach a host-generated spatial scene

With `--scene-inbox` the service also advertises
`spatial_scene_attachment: true` when it can archive region sets.
Publish each finished v3 regional GBSC file to the private inbox under
`<lowercase-sha256>.gbsc`. Then send one request for the entire set:

```json
{"op":"attach_scene_tiles","revision":"REVISION","digests":["DIGEST_1","DIGEST_2"]}
```

The service checks the digests and verifies that all blocks describe one
retained revision and view pipeline before publishing the set. It accepts
up to 1,024 blocks of up to 2 MiB each. The greeting reports
`scene_attachment_limits` with `max_bytes` and `max_seconds`.
Defaults are 128 MiB of raw GBSC data and 30 seconds. A native host may
launch the service with `--scene-attachment-bytes` (up to 512 MiB) and
`--scene-attachment-seconds` (up to 120 seconds). The independent package
intake and transfer budgets still apply to those operations. The receipt contains
`revision`, `tile_count`, `tile_bytes` and `scene_index`. Keep the inbox
files until acknowledgment. An exact retry returns the verified set
again. The editor checks the inbox files and retained blocks directly on
an exact retry, without writing another staged copy. A different set at
the same revision is refused. The request makes
no model or branch changes.

Check `EditorClient::spatial_scene_attachment()` before calling
`attach_scene_tiles()` from the worker supervising the host integration.

For the native BIMopen worker, `HostSceneInput::stage_wire_region` writes
one bounded v3 region to a temporary file in the existing private inbox,
syncs it and publishes it under its digest without clobbering. It accepts
an existing exact file and returns the digest to pass to
`EditorClient::attach_scene_tiles`. The caller supplies the retained
revision, declaration, view scope and checked host query data. To prepare the automatic partition,
use `HostSceneInput::stage_wire_tiles` with the wire-byte limit from
`EditorClient::scene_attachment_limits()`. It finishes all blocks in private scratch storage before offering
their digest-named files. Send the returned digest list in one attachment
request. If a failure occurs during publication, files already offered
remain available for an exact retry.

### Publish an archived scene during an edit

Start the editor service with `--scene-outbox OUTBOX`, using an existing
private directory separate from the model repository. The greeting
advertises `scene_publication: true`. Once the host has attached the scene
for a retained revision, send this request:

```json
{"op":"publish_scene_transfer","revision":"REVISION"}
```

The response identifies the project, revision, index, transfer ID and
transfer size. The service verifies the archived scenes and publishes
`OUTBOX/REVISION/scene-set.bin` and `manifest.bin`. A
[configured scene subsystem](RESUMABLE-TRANSFER.md#watch-a-remote-branch)
can serve the outbox directly. The first publication fixes the available
scene levels for that revision in this directory. The operation refuses
an existing destination. After a lost reply, inspect the published
manifest or request the revision through the configured subsystem.
The transfer budgets apply to the carrier, with a default of 64 MiB
and 30 seconds. Use `EditorClient::publish_scene_transfer` on the
host's background worker.

### Receive a scene package during an edit

A service launched with `--scene-inbox` advertises `scene_package_limits`
with `max_bytes`, `max_seconds` and `max_revisions`. Current limits are
128 MiB including the index and checksums, 30 seconds for cooperative
verification and preparation, and 256 revisions. A missing or null
capability indicates that the operation is unavailable on the connection.

After importing the model delta, place the complete directory created by
[scene pack](RESUMABLE-TRANSFER.md#send-the-scenes-selected-for-retained-revisions)
at `INBOX/<scene-index>/`. Use the lowercase expected index digest as the
directory name. Publish the directory after its copy is complete. A cached
SSH download can [write the package to the inbox](RESUMABLE-TRANSFER.md#send-the-scenes-selected-for-retained-revisions)
while the editor remains open. If the sender has configured the revision
scene subsystem, a worker can discover and deliver the package without
opening the local repository:

```sh
bimv exchange transfer fetch-scenes-ssh HOST CACHE INBOX --project PROJECT --revision REVISION
```

Use the project ID from the verified editor greeting and the exact retained
revision. A `not_published` result allows a later retry after geometry is
published. With `partial`, repeat the command to resume. When the result
is `delivered`, use `package.scene_index` in the editor request:


```json
{"op":"import_scene_package","expected_index":"SCENE_INDEX"}
```

The service resolves the package within the configured inbox and verifies
the index, scene checksums, retained revisions, adapter declarations and
local scene conflicts before installation. Its response reports the project,
revisions, scene commitment, index digest, and counts of `installed` and
`already_present` scene files. The prepared edit, working branch and received
references remain in place. The same-process preview can open the installed
geometry immediately.

Keep the exact package until installation is acknowledged. A sidecar I/O
failure can be retried on the same connection. If the reply is lost, reconnect
and retry with the same index. The Rust client exposes
`scene_package_limits()` and `import_scene_package()`. Schedule this
synchronous request on the host's background worker.

### Optional spatial scene exchange

A service with an inbox or outbox advertises `spatial_scene_packages`
when it supports spatial sets. Check that flag and the relevant inbox
or outbox capability before using `"include_spatial":true` in a
`publish_scene_transfer` or `import_scene_package` request. Ordinary
requests continue to use version-1 packages. An opted-in publisher
produces version 2 when the selected revision has a spatial set.
The import receipt includes the `spatial` commitment and
`spatial_installed` count for a version-2 package. Retrying an identical
installed set returns zero newly installed spatial sets.

Rust hosts can use `spatial_scene_packages()`,
`publish_spatial_scene_transfer()` and `import_spatial_scene_package()`.
The same negotiated byte and revision limits apply. Both scene-only
operations retain the model revision and live working-branch head.

## Open an edit session in the background

When the greeting advertises `background_open_edit`, the editor connection
can start one baseline verification with `open_edit_start` and an exact
`revision`. The reply carries `job`, `revision` and `state: "running"`.
The same connection remains available for operations such as reading the
working head. There can be only one opening job and no active edit
session while it verifies the baseline.

Poll `open_edit_poll` with that `job`. A `running` reply means there is
still no session. The reply's `verified_records` counts decoded model
records, excluding the adapter declaration. It advances in checkpoints of
1,024 during verification. The count is provisional and may stop early if
verification fails or is cancelled. Once verification completes, a
successful poll rechecks the branch head and returns `opened` with the
usual `session` object and its exact record count.
Only this poll installs the session. If the branch advances during the scan
or before collection, the opening refuses and the host can select the
new head. The ordinary expected-head guard still applies to future saves.

Call `open_edit_cancel` with the job ID to request cooperative cancellation.
It returns `cancelling`. Poll until the job returns `cancelled` so its
slot can be reused. Cancelling before collection discards even a baseline
that the worker already verified. Terminal repository errors retain their
normal handling. An uncollected opening is cancelled on connection exit.
This keeps the editor protocol responsive during baseline verification;
a cancellation is observed at a verification checkpoint.

Rust hosts can use `background_open_edit_available`, `start_open_edit`,
`poll_open_edit_progress` and `cancel_open_edit`. Older services can omit
the progress counter. `poll_open_edit` still returns the state alone, and
the synchronous `open_edit` remains available to existing clients.

## Save and recover

A Rust host can use the [editor client crate](../crates/bimv-editor-client)
with the child process's private pipes. `EditorClient::connect` takes an
independently obtained project ID, physical replica ID and working branch.
Read the physical replica ID with `bimv storage status` before starting the
owner. The client checks the greeting before sending requests. The client exposes the save
operations below and accepts the adapter contract's `RecordBatch` directly.
It bounds frames, matches replies to requests and keeps prepared tokens
within their connection. The host supervises the process and keeps the exact
batch until it resolves any lost acknowledgement.

Use the blocking client from a background worker. `open_edit` reports the
retained baseline and declaration. `prepare_edit` stores its token in the
client. Call `commit_edit` and `discard_edit` on that same client. If a
response is lost, the connection stops accepting requests. Reconnect to
that replica, then call `recover_edit` with the original batch. A verified
miss is represented by an explicit `null` receipt. The client also checks
that save and recovery receipts report local draft durability and no semantic
validation. A fresh save must agree with the resulting session and the
prepared declaration; a retry after an acknowledgement must return the same
receipt revision. A response that violates these checks closes the client
connection. Batch capture and applying revisions to the host document remain
the host adapter's responsibility.

1. Call `open_edit` with the current branch `revision`. The result contains
   `session` with `revision`, `declaration`, `records`, and `record_bytes`.
   The baseline must use the generic adapter projection with exact-record
   reconstruction and declared incremental batch support. A bounded
   declaration lookup checks those capabilities before scanning the
   baseline. A compatible baseline still verifies every structural node
   and record in a pinned read and matches the scanned declaration to the
   preliminary observation. The lookup and scan share the configured
   opening time budget. Native
   node decoding borrows the checked bytes, and the walk reuses the parent
   rank when checking child placement. The service checks the working head
   again after baseline verification and refuses to open the session if it
   has changed. Later writes still guard their exact expected head. The
   parent obtains batches from the matching host adapter.
2. Call `prepare_edit` with a `batch` object containing `base`,
   `declaration`, `transaction`, `message`, and `changes`. Each change
   contains byte arrays `namespace` and `key`, an explicit `expected_blob`
   (null for absence), and an explicit `value` (null deletes, an empty array
   preserves a present empty payload). Blob IDs bind the projected envelope.
   Persist the exact batch and transaction in the parent if it must recover a
   receipt after a restart. The result includes a token equal to this request
   ID. Preparing checks all affected preimages in one pinned native read
   after the batch limits have been checked. It stages one batch in memory
   and rechecks the repository's storage and format before returning.
3. Call `commit_edit` with the `token`. The result contains a durable native
   `receipt`, the advancing `session`, and `semantically_validated: false`.
   If the connection survives, the parent can retry with the same token and a
   new request ID. The original revision is returned with `replayed: true`.
   An ordinary draft that replaces several existing values writes their
   shared tree paths together after checking every preimage. This preserves
   the same revision and receipt as applying the replacements individually.
4. Call `discard_edit` with the exact token to release the in-memory slot.
   Discard never reverses a committed revision. After discarding, send the
   next batch against the advancing revision or use `close_edit` to drop the
   baseline. Both methods return an empty result.

For a lost acknowledgement after a child exits, open a new connection to the
same physical replica and edit branch and call `recover_edit` with the exact
original `batch`. When the transaction is retained, one pinned read
transaction checks the declaration at the exact base revision and every
affected record preimage. BIMopen Versions reconstructs the canonical request, matches
it to the retained transaction, and verifies the resulting native root.
This verifies the retained edit within its affected-record scope. Complete
integrity verification remains a separate operation.

A Linux integration test feeds two batches for an independent record
fixture through the Rust client and real supervised child. It checks each
batch against the before and after fixtures, loses the first acknowledgement,
reconnects and recovers the receipt, then saves another revision. Reopened
native snapshots match the exact expected records, including insertion and
subsequent deletion of a present empty value. This qualifies the synthetic
client path; it does not exercise BIMopen document capture.

When the receipt is absent, BIMopen Versions checks the adapter declaration
at the exact historical revision before scanning the baseline. A verified miss
still requires the complete scan under the launch baseline limits.
If the transaction becomes visible during that verification, recovery checks
the receipt and reconstructs its resulting root in the same pinned read.
The adapter request deadline applies during receipt reconstruction in both
the initial lookup and this second lookup.
The result contains `receipt` (null on a verified miss) and
`semantically_validated: false`. Recovery leaves the working branch, any
open edit session and its prepared batch in place. On a verified miss,
inspect the current branch and prepare a fresh attempt only when its guards
still match. If recovery refuses because storage requires attention, use the
[storage recovery procedure](MODEL-HISTORY-DURABILITY.md) before attempting
another write.

When the greeting advertises `background_recover_edit`, the host can send
`recover_edit_start` with that same `batch`, then send `recover_edit_poll` or
`recover_edit_cancel` with the returned `job`. Responses include `revision`
(the historical base), `verified_records` (complete-baseline scan progress),
and `state` (`running`, `cancelling`, `cancelled`, or `recovered`).
Only `recovered` supplies the receipt or verified miss and
`semantically_validated: false`. A fast retained receipt may complete with
zero scanned records. Recovery and edit opening share a single background
slot. Polling a recovery job does not activate or replace an edit session.
The Rust client exposes this flow through `background_recover_edit_available`,
`start_recover_edit`, `poll_recover_edit`, and `cancel_recover_edit`. The client
checks the job identity, baseline, record progress, and explicit receipt or
miss before returning a completed result to the host.

Complete baseline verification uses separate limits for record count
(`--baseline-records`, one million), logical record data
(`--baseline-bytes`, 512 MiB), encoded input (`--baseline-input-bytes`, 1 GiB),
work (`--baseline-work`, two billion units) and duration
(`--baseline-seconds`, 30 seconds). These limits apply to `open_edit` and the
complete verification on a recovery miss. Per-request edits and recovery
request reconstruction use separate native adapter budgets.
The one prepared slot has a 16 MiB logical retained-buffer limit. These limits
exclude native cache memory. Edit and other mutation requests run
synchronously. An accepted commit continues if the pipe disconnects.
Keep the editor's UI responsive by driving the pipe from a background task.

The receipt records a local unattributed draft. Host semantic validation,
user signatures, multi-client authentication, automatic watcher delegation
and shared admission are separate contracts. Prepare the branch with the
[initial import](#import-the-first-editable-version) or the equivalent native
library API before launching the editor owner. The BIMopen change feed and
its user interface are still pending.
