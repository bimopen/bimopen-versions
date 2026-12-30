<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Local workflow delivery priority

BIMopen Versions's delivery priority is a usable BIMopen-oriented local workflow: save a version, inspect history, create a branch, compare changes, and integrate selected work with explicit conflicts. Experimental adapter, integration and offline exchange components now connect that local sequence without a voter cluster or mandatory signing. This is a locally exercised subset, with final aggregate qualification recorded separately; it is not stable storage or a complete collaboration product.

Keep the implemented signing, protected software-key and independent host-trust interfaces as foundations. They do not authenticate the unsigned offline exchange path or complete the user workflow. Distributed consensus and shared admission remain planned, not implemented; their design is not an end-to-end delivery claim. Independent model/history floors, completed-history reconstruction and explicitly confirmed proposed-state recovery are implemented experimentally. Administrative resolution of incompatible policies and further filesystem, platform, power-loss and long-history qualification remain release blockers for a stable-storage claim.

## Delivered initial subset

The experimental [native-record adapter](BIMOPEN-ADAPTER.md) now imports exported version-2 copies, retains complete supported raw rows in local history/branches, compares native element envelopes, and writes new native files without overwriting originals. CLI import/history/diff/export, two actual-copy round trips, bounded malformed-input tests and portable compilation checks have executed.

Archive import/export preserves both saved rows and the working journal; saved/recovered selection currently changes only the element comparison projection. A separate [local integration workflow](LOCAL-INTEGRATION.md) retains three-way whole-record conflicts, decisions and atomic target/completion publication with an explicit unvalidated-result opt-in. [Offline exchange](OFFLINE-EXCHANGE.md) now transfers full local-draft history and stable unsigned branch observations without advancing model branches. Local CLI tests connect native import, branch exchange, explicit integration and native export while preserving unknown supported data. Final suite/platform qualification remains recorded in implementation status.

New protected replicas retain exact redo and independently synced model/history floors. Normal opening quarantines native state inconsistent with surviving floor evidence, including an older database or unresolved Prepared outcome, rather than silently selecting an earlier model version. Completed-history recovery and explicit, confirmed Prepared recovery publish a new replica while preserving the original source; Prepared recovery requires an existing independent host store and respects its known policy floors and exact retained pending operations. Incompatible known policy is not reset or overridden. See [model/history durability](MODEL-HISTORY-DURABILITY.md) for commands, budgets and remaining qualification.

The experimental [native-session API](INCREMENTAL-NATIVE-SESSIONS.md) now accepts bounded record batches after one complete baseline validation. It preserves all existing native namespaces, checks exact preimages and final placement, and retains original successful retries without rewinding its cached revision. Opening still scans and hash-checks the complete baseline in one pinned traversal. It borrows payloads instead of building a complete native payload map, but temporarily retains O(saved IDs) bounded identity memory. The same envelope validator serves `NativeSnapshot::validate` and the full repository loader. Full native import, the complete-snapshot diff and default integration profile 1 still materialize complete snapshots. Export streams validated rows. The opt-in [profile-2 integration workflow](INCREMENTAL-INTEGRATION.md) instead reuses a completely validated private base and bounded endpoint deltas for whole-record previews, persistent decisions and atomic local finalization. A reusable Rust facade avoids repeating base validation between compatible calls; each separate `--incremental` CLI command still scans its complete base. A separate [native comparison/adoption API](NATIVE-COMPARISON.md) now produces all changed raw records and Saved/Recovered element summaries from an exact private baseline, then explicitly acknowledges a consumed target into the session without a model write or merge. The opening change is not a constant-memory or process-RSS guarantee. The session is a local library boundary, not a live editor feed or a restartable editor event log.

Session APIs share an immutable repository borrow without changing configured draft limits. Private association/base/evidence and health/profile checks guard comparison adoption; an observed matching head is not continuous freshness. Fresh batch writes recheck the local-draft profile atomically. Conservative depth refusal requires an explicit new full opening when the host chooses to revalidate, rather than a hidden full scan.

Stable lineage/identity mapping, host-generated recovery placement, qualified semantic integration and editor overlays remain unfinished. Native version-2 codec support does not qualify future versions or migrations.

## Roadmap and current boundary

The [generic contract](ADAPTER-CONTRACT.md) provides the portable boundary, conformance harness and opaque adapter. BIMopen exposes raw contract views, including an unchanged projection-1 reader, and shares core session ownership and leases. The [explicit structured workflow](STRUCTURED-WORKFLOW-CLI.md) uses the common integration and replay engine. Historical routes retain their compatibility and require a separate migration decision before deprecation. The editor protocol is available for host integration. The BIMopen user interface remains open work.

The BIMopen integration is intended to ship as a runtime plugin, following the
packaging pattern already used for BIMopen's runtime plugins. The command
plugin interface can query the active document and ask the host to save a
file. This provides a path for manual scene export from the active model.
The collaboration workflow also needs host operations for document
lifecycle, bounded change batches and guarded application of model
revisions. The host supplies permanent element identities
and its versioned reference schema. The BIMopen Versions editor protocol is one candidate
for connecting a host-owned native service to the plugin workflow. The
supported plugin API version and backend on each platform remain open.

| Phase | Current status | Remaining user-visible outcome |
|---|---|---|
| Local versions, history and branches | Implemented experimental core/CLI | Stable-storage and recovery qualification remains open |
| Opaque file history | [Local CLI save, binary comparison and exact restore](OPAQUE-FILES.md) | Broader file-size and platform runtime qualification |
| Native archival import, comparison and export | Native version-2 codec plus [record-exact 2027 archives](BIMOPEN-ADAPTER.md#native-2027-archive), including document slots | Qualify further codec/migration pairs and larger real projects as the format evolves |
| Persistent record-level integration | Experimental default complete-snapshot profile 1, opt-in bounded-delta profile 2 and edited whole-record DAG profile 4 | Permanent identity, dependency/reference rules and qualified semantic validation |
| Offline full-history exchange | Experimental full-history union and [whole-chunk local resume](RESUMABLE-TRANSFER.md), explicit [cache retirement/collection](TRANSFER-CACHE-LIFECYCLE.md) and [read-only cache discovery/status](TRANSFER-CACHE-DISCOVERY.md) | Sparse authenticated exchange, network service and broader interruption/platform/capacity qualification; no implicit merge |
| Incremental model exchange | [Local pull](OFFLINE-EXCHANGE.md#incremental-local-pull), [resumable portable delta](RESUMABLE-TRANSFER.md#resume-a-portable-delta) or [SSH delta synchronization](RESUMABLE-TRANSFER.md#synchronize-a-remote-branch-over-ssh) against a verified base. Event-enabled sources explicitly select model-only exchange. | Automatic editor intake and authenticated exchange of complete shared history |
| Offline reference-event evidence | [One event and its exact dependencies](OFFLINE-EXCHANGE.md#transfer-a-retained-reference-event), with resumable transfer and optional omission of shared revision closures, named explicitly or selected from a multi-branch offer. | Authenticated remote transport |
| Native replica observations | Experimental [pinned inventories](REPLICA-INVENTORY.md), [paired read-only differences](PAIRED-REPLICA-INVENTORY.md) and [bounded redacted CLI](PAIRED-INVENTORY-CLI.md) after complete opening verification | Sparse intake, remote protocol, distributed progress and shared admission |
| Native local-save journaling and selected recovery | Experimental atomic model/outcome writes, typed retained-intent lookup and [selected recovery/continuation](SELECTED-NATIVE-SAVE-RECOVERY.md) | Complete editor capture, queue discovery/authority, cancellation, consumption and working-file materialization |
| Incremental native-record batches and comparison | Experimental library sessions, complete owned deltas and explicit guarded in-memory adoption after complete baseline opening | Connect an editor event source/consumer, automatic following and restartable editor-queue handling |
| Native reference inspection | Experimental recognized paths, before/candidate reports and opt-in incremental recognized indexes for native batches, explicit clean Saved comparison/adoption and mapped-candidate native replay; [synthetic maintained-index qualification](benchmarks/native-reference-index-2026-10-24.json) through 10M saved objects under explicit limits | Complete resource/dependency coverage, ordinary integration index adoption, editor feeds, edit-impact/gating and qualified model validation |
| Incremental editor workflow and visible comparison | [Initial import of host records](EDITOR-STDIO.md#import-the-first-editable-version), supervised local edits, cancellable revision comparison, [bounded record reads for an overlay](EDITOR-STDIO.md#read-selected-records-for-an-overlay) and [restartable discovery of incoming revisions](EDITOR-STDIO.md#receive-remote-history-during-an-edit) | Host change feed, geometry overlays, latency and undo grouping in the editor |
| Multiple-parent local history | Experimental explicit DAG capability and integration profiles 3/4 | Broader graph/history/platform qualification; no signed merge intent |
| Rebase | Experimental guarded LinearSource engine/CLI plus clean native-record replay, retained choices including adapter-2 edited values, genuine empty-result skips, cancellation and atomic reference publication | Qualified native semantics/identity, preserve-merges, signed reapplication and editor workflow |
| Compensating undo | [Preview and revert a local model revision](#undo-a-revision) with a new commit and exact record preconditions | Adapter validation, persistent conflict resolution and signed compensation |
| Model-history durability and recovery | Experimental independent floors, completed reconstruction and confirmed policy-coordinated proposed-state recovery implemented | Incompatible-policy administration, verified checkpoint coverage and long-history/filesystem/platform/power-loss qualification |
| Local review proposals and comments | [Open and inspect a proposal](#start-a-local-review) at exact model revisions with retained comment anchors | Signed comments, offline comment packets and approval evidence are available; shared review and protected publication remain open |
| Network collaboration and shared review | [Clone a published checkpoint](RESUMABLE-TRANSFER.md#create-a-complete-replica-over-ssh), [watch a configured branch](RESUMABLE-TRANSFER.md#watch-a-remote-branch), or [fetch model deltas while the editor owns the repository](EDITOR-STDIO.md#receive-remote-history-during-an-edit) over SSH | Automatic intake with a persistent editor owner, peer enrollment, distributed review and shared admission |

Identity/dependency semantics and incremental editor operation are the next product priorities alongside the remaining recovery administration and durability qualification. The existing authentication interfaces support later verified workflows; unsigned local drafts and claimed exchange origins do not acquire those guarantees automatically. Consensus is a separate unfinished foundation, not evidence that network review or collaboration is delivered.

## Verified integration boundaries

The following observations describe the currently inspected BIMopen implementation, not a frozen native format or permanent table layout. The `.bimopen` format is evolving. Its current foundations require explicit adapter handling:

- Native element identifiers are document-local `u64` counters. Existing objects keep their numbers during ordinary edits, but disconnected copies can allocate the same number, and restoring an editor undo snapshot can reuse a number for a different newly created object. Treat concurrent-add and delete/recreate ambiguity conservatively; numeric equality alone does not establish permanent object identity.
- `Document::changes` compares two copy-on-write snapshots by allocation identity in a linear map walk. It is non-destructive, but it is neither a persistent event feed nor a semantic comparison of independently loaded files. Independently loaded equal records need content-based comparison.
- The native project description has no persistent global project UUID. Establish an explicit BIMopen Versions project/lineage binding outside originals; filenames and descriptive names cannot establish it.
- Loading older documents can add defaults or migrate values. Retain raw source preimages and make any normalization versioned and visible.
- Project header changes are separate from element changes. Units, project parameters, view settings, drawing order, documentation and allocation counters must also be retained and compared.
- The native database separates elements, types, views, metadata, blobs, families and a working journal. The journal retains current unsaved changes and is cleared by save/discard; it is not an append-only version history.
- Native project opening can request write access, and project-object cleanup can discard the working journal. Inspection must operate on an explicitly exported/quiescent copy or a qualified read-only snapshot; originals must remain untouched.
- JSON document conversion does not preserve all database-only blob/family records. A complete adapter must retain those records and unknown supported opaque data, not only the document's visible elements.
- Some imported geometry is inline in element payloads. Large records require a qualified resource/chunk mapping or an explicit bounded rejection. Never truncate content to fit BIMopen Versions's current signed-edit limits.
- Native blob keys are not BIMopen Versions cryptographic commitments. Preserve the original key mapping and hash the actual retained bytes with BIMopen Versions's own content identity.

The current undo representation already shares element payloads through `Arc`, while document snapshots clone their maps and header collections. Replacing undo storage with BIMopen Versions needs a separate latency, grouping, cancellation and memory qualification; a persisted version is not automatically one editor undo step.

## Evolving native formats

The `.bimopen` file format is not final. Keep native layout, table names, encoding and migrations inside versioned adapter codecs, outside BIMopen Versions's format-independent history and integration engine. The logical integration boundary represents element identity, properties, relationships, document context, resources and changes; it must not depend on today's database layout or `Document::changes` implementation.

Each imported version must retain an adapter manifest identifying the source format/version, adapter/normalization version, source identity scheme, explicit project/lineage binding and supported read/write capabilities. A future native UUID scheme must be mapped explicitly to retained BIMopen Versions identities rather than changing historical object identity by accident. An adapter projection is versioned data; decoding the same source through a different normalizer is not automatically the same canonical content.

Retain original supported source preimages and resource mappings. Reading a historical BIMopen Versions version uses the recorded compatible decoder; exporting it to a newer native format is a separate explicit conversion into a new file. Conversion must not rewrite earlier commits, content identities or signed evidence. If migration changes the logical model, represent that change and its provenance in a new version.

Separate capabilities for exact archival preservation, object-level inspection/comparison, qualified integration, and writing a particular native version. An unknown newer format may be archived as opaque original bytes where explicitly supported, but that does not imply object-level collaboration or safe native export. Refuse unsupported edits/exports and incompatible cross-version integration explicitly; never guess a schema, silently discard unknown data or convert everything to a mesh.

Qualification must cover every advertised read/write version and migration pair, including added/removed fields, unknown records/resources, identity-scheme changes and independent reloads. Preserve old-version round trips where claimed. Coordinate a logical adapter/change interface with BIMopen as its implementation evolves; a stable BIMopen Versions interface does not require freezing its native file format.

## Native adapter: delivered subset and remaining gates

The BIMopen Versions-owned Rust adapter operates on exported copies. It identifies the supported native schema, reads one consistent snapshot, preserves complete supported table records and records a versioned adapter manifest. The initial archive preserves both saved rows and the working journal. The [export state selector](BIMOPEN-ADAPTER.md#export-a-model-state) can write the saved state or recover the journal into a new file with host-declared placement.

Element identity must span the native element/type/view table placement: moving an existing element between those tables must not silently create a new object. Raw table records still need separate namespaces. Reject ambiguous duplicate element IDs and preserve the mapping to native identifiers.

The first comparison reports additions, modifications and deletions by element, plus separate header/resource changes. Exact bytes and content hashes establish unchanged data across independent loads. Model-aware summaries can identify supported object kinds without claiming complete semantic merge or dependency validation.

Export creates a new materialized project file and never overwrites the source. The delivered no-edit raw-row round trip preserves supported records, header, resources and the working journal. The selected-state writer preserves other rows and requires an exact host placement declaration for journal upserts. Unsupported schemas or unpreservable records fail explicitly.

## Prepare a local export from a retained revision

Select the exact revision to materialize; the command does not follow a
branch head. It writes a new native file and returns a temporary receipt in
its JSON response:

```sh
bimv bimopen deliver project.bimv "$REVISION" offline-delivery.bimopen
```

The receipt is marked `local_export_only`. It identifies the project,
revision, export mode, native codec and record counts, and reports
`semantically_validated: false`. It is not stored beside the file and does
not assert a verified author or issuer, a delivery base, produced documents,
complete dependency closure, approval or model validity. This provides a
local offline materialization from the data already retained in BIMopen Versions; it
does not complete REL-01 or REL-04. See [native export](BIMOPEN-ADAPTER.md#export-a-model-state)
for the supported archive, saved and recovered modes and their limits.

## Local integration milestone

Experimental record-level subsets are implemented in the default [complete-snapshot workflow](LOCAL-INTEGRATION.md) and opt-in [bounded-delta workflow](INCREMENTAL-INTEGRATION.md): verified common ancestry, preserved alternatives and decisions, and explicit unvalidated finalization. Those profiles retain one-parent model results and separate original source provenance. The explicit [profile-3 local DAG workflow](MERGE-DAG.md) additionally retains both true model parent edges after capability migration. None supplies permanent identity or dependency/reference validation. The full milestone requires:

1. Apply changes made on only one side when their recorded preconditions still hold.
2. Recognize identical changes to an established base record. Equal bytes alone cannot resolve ambiguous independently created object identities.
3. Retain edit/edit, edit/delete and concurrent-add identity collisions as explicit persistent conflicts.
4. Reject materialization while required conflicts or known broken references remain unresolved.
5. Record the selected resolutions and their provenance in the new version.

Do not equate record-level non-conflict with semantic compatibility. Host/type/material/view relationships and document-wide settings can couple different elements. Field-aware automatic merging follows qualified identity and dependency rules; it is not implied by this initial workflow.

## Visible result and offline exchange

Expose comparison data suitable for an editor overlay: added, changed and removed elements, with before/after identity and content references. Removed objects need their previous geometry for a visible comparison. The adapter/CLI can deliver this data before an editor integration exists; a colored BIMopen view requires a separate editor change and must not be advertised as implemented prematurely.

The implemented offline subset uses bounded verified bundles suitable for transfer through a shared folder or removable drive. It joins full local-draft object/transaction history, forwards immutable advertisements unchanged and adds stable received references. Catalog initialization and head guards are explicit. [Resumable local transfer](RESUMABLE-TRANSFER.md) retains verified complete row chunks across process restarts; explicit [cache lifecycle operations](TRANSFER-CACHE-LIFECYCLE.md) retire only guarded transport artifacts. [Read-only cache discovery](TRANSFER-CACHE-DISCOVERY.md) reports existing transfers and pending/completed maintenance claims without repairing them; completed status is not a synchronized acknowledgment. [Local paired inventory comparison](PAIRED-INVENTORY-CLI.md) exposes bounded redacted differences after complete verification of both replicas, without moving heads or printing durable cursors. Final native verification and union still process complete retained history. No source label is authenticated, no model branch moves automatically, and incompatible signed repository profiles are refused instead of silently converted. See [offline exchange](OFFLINE-EXCHANGE.md) for exact commands and limits.

Importing bytes, selecting a local branch and integrating work remain separate actions. Imported workflow metadata retains its original names; creating a new local integration from retained model revision IDs is distinct from renaming a received workspace. The exchange engine treats model bytes opaquely, so it does not migrate an evolving `.bimopen` format or extend an adapter codec's supported versions. A network service, public endpoint and voter cluster remain unnecessary for this experimental local sequence.

## Inspect and fork a branch

```sh
bimv branches repository --limit 50
bimv branch repository design/option-b --from "$REVISION"
```

The list returns branch names and heads in name order. Pass its
`next_after` value with `--after` to continue. Creating the branch
points a new name at the selected revision and shares its existing
model content. The [editor protocol](EDITOR-STDIO.md#list-and-create-branches)
also lists and creates branches while it owns the repository; guarded deletion
is available separately with its explicit startup capability.

To bring an alternative into the active working branch, select its head
and the active head through the [editor integration workflow](EDITOR-STDIO.md#integrate-another-local-branch).
Review the predicted changes, resolve conflicts and confirm the merge
explicitly. The source branch keeps its own history. If either branch
advances, inspect or cancel the old workspace and start a new one with
the updated heads.

## Compare two branch histories

In the local browser History view, select your working branch. Each loaded
received reference with a different tip offers **Compare with** that
working branch. The action passes both exact displayed revisions to the
viewer without selecting or advancing the received branch. Refresh the
project to load imports made since the last observation.


Resolve each branch with `bimv head`, then compare the exact saved tips:

```sh
bimv history-distance repository "$LEFT" "$RIGHT"
```

The result counts revisions reachable only from the left tip, only from
the right tip, and from both. The walk follows every merge parent. A zero
left-only count means the right history already includes the left tip.
Counts are based on retained revisions. A rebase can still leave unique
revision IDs even when the file contents agree. The command performs a
bounded read and returns no partial counts on refusal.

## Close a local branch

Remove an ordinary LocalDraft branch name only after confirming its exact
head. For a nonempty branch, supply that revision:

```sh
bimv head repository --branch design/option-b
bimv branch-delete repository design/option-b --expected-head "$HEAD"
```

To close it only after integration into another working branch, add
`--merged-into main`. The command verifies that the observed source head
is reachable from the destination head through revision parents, including
merge parents. It rechecks both branch heads in the same write transaction
that removes the source reference. A missing, empty, changed or unrelated
target refuses the deletion. The graph inspection is bounded and may
refuse a history beyond its limits.


For an empty branch, use `--expected-empty`. The operation removes the
reference and retains its revisions, objects and transaction history; it
does not run garbage collection. A later branch can be created at any
retained revision. This command can remove `main` as well, so restore that
name explicitly if the project expects it. Managed `received/`, `exchange/`,
`review/`, `workflow/` and `rebase/` references, and all non-LocalDraft
repositories, require their owning workflow or policy-authorized operation.
The expected-head check and reference removal occur in one durable write.

## Undo a revision

The [editor protocol](EDITOR-STDIO.md#revert-a-local-revision) exposes
preview and apply while the editor owns the repository.

Use `bimv head` to obtain the current head of the working model branch.
Give `revert preview` that head and the revision to undo. The preview
reads immutable history and changes no branch.

```sh
bimv head repository --branch structures
bimv revert preview repository "$REVISION" --expected-head "$HEAD"
bimv revert apply repository "$REVISION" --branch structures \
  --expected-head "$HEAD" --transaction "$TRANSACTION" --allow-unvalidated
```

The revision must be reachable from the expected head. For a merge, pass
`--mainline` with the one-based parent number to both commands. BIMopen Versions
compensates the changes relative to that parent. For a root revision,
the baseline is the empty model. A merge and all its parents stay in the
history, so a later merge still sees those ancestors as integrated.

For each record changed by the selected revision, the preview shows its
before, after and current identities. BIMopen Versions restores the before value if
the record still has the after value. A record already at its before
value needs no change. Any other value conflicts and stops the whole
operation. Records outside the original change keep their current values.
When every record is already restored, the command reports that no
changes remain and creates no revision.

Apply uses the normal local draft writer, with the expected branch head
and record identities checked atomically. If the branch advances before
the first application, obtain the new head and review a new preview. To
recover the receipt after a lost response, retry with the original head,
transaction ID, mainline and message. The new revision records the
reverted revision ID and the chosen parent in its message. This is a
whole-record operation for LocalDraft model branches. It reports
`semantically_validated: false`, requires explicit acceptance of that
result and leaves dependency-aware validation and conflict resolution to
separate workflows. Preview is bounded by the local graph and tree
comparison limits and the repository's changes-per-commit limit.

## Start a local review

List retained proposals without first knowing their transaction IDs. The
page is ordered by the local review reference name; pass `next_after` as the
exclusive `--after` cursor to continue. Each row reports its immutable review
head, title, status and whether the observed source and destination branch
heads still match the proposal.

```sh
bimv review list repository --limit 20
bimv review list repository --after "$NEXT_AFTER" --limit 20
```

The listing is read-only and local to this replica. A matching pair of model
heads reports only that those refs matched when read; it is not an approval,
authorship check, semantic validation or shared-review state. A malformed
reference encountered in the bounded page fails the listing instead of being
silently skipped.

Open a proposal against the current source and destination heads. Use an
explicit common ancestor as the base. The optional `--candidate` names
an existing result that descends from the destination revision.

```sh
bimv review open repository --source-branch structures --source "$SOURCE" \
  --destination-branch main --destination "$DESTINATION" --base "$BASE" \
  --transaction "$REVIEW_ID" --title "Review structural changes"
bimv review comment repository "$REVIEW_ID" --expected-head "$REVIEW_HEAD" \
  --transaction "$COMMENT_ID" --text "Check the opening width."
bimv review history repository "$REVIEW_ID" --limit 20
```

Use the opening transaction ID as the review ID. Each mutation returns
its review revision in `local_review.receipt.revision`. Use it as the
next expected review head. Repeat an exact operation with its original
transaction ID and inputs to recover a lost receipt. For older events,
pass the returned `next` revision as the inclusive `--start` cursor.

A comment without an anchor file is project-level. To attach a comment
to a specific revision, pass `--anchor anchor.json`. The anchor's
`kind` is one of the following:

| Kind | Fields |
| --- | --- |
| `project` | None |
| `branch` | `branch`, one of the two branch names recorded by the proposal |
| `revision` | `revision`, one of the proposal's exact revision IDs |
| `element` | `revision` and `element`, the BIMopen Versions record ID in that revision |
| `property` | `revision`, `element` and a host-defined `path` |
| `viewpoint` | `revision`, a host-defined `format` and opaque UTF-8 `data` |

The element address is checked in the anchored revision. The property
and camera formats are host declarations. The original anchor stays
available after subsequent edits or deletion. History shows the
observed branch heads and whether they still match the proposal. An
advanced branch leaves the proposal and discussion intact.

Close an exact open review head to end discussion, or supersede it with
a new proposal for the same source and destination branch names. Supply
the current model heads and a changed revision context for a replacement.

```sh
bimv review close repository "$REVIEW_ID" --expected-head "$REVIEW_HEAD" \
  --transaction "$CLOSE_ID" --reason "Withdrawn"
bimv review supersede repository "$REVIEW_ID" --expected-head "$REVIEW_HEAD" \
  --transaction "$SUPERSEDE_ID" --replacement "$NEW_REVIEW_ID" \
  --source-branch structures --source "$NEW_SOURCE" \
  --destination-branch main --destination "$NEW_DESTINATION" --base "$NEW_BASE" \
  --title "Review revised design" --reason "Updated the model"
```

These are alternative actions on an open proposal. Supersession writes
the terminal event and the replacement opening in one transaction. If
either proposal or model heads differ, the transaction aborts. The
response includes both receipts. Retry with the original expected head,
two IDs and proposal contents to recover both receipts. History reports
`open`, `closed` or `superseded` and verifies the reciprocal links.
Discussion already recorded on the previous proposal remains there.

The review is an unattributed LocalDraft on a dedicated
`review/<id>` ref. Opening checks the model heads in the writer.
Comments add immutable revisions on that ref. Model branches remain
at their prior heads. Full backup and restore retains the review,
history and referenced models. A selected native closure transfer
does not traverse model revision IDs encoded in review payloads.
Shared review discovery, comment reattachment and protected
publication remain separate work.

### Sign a comment and verify its author

Use an open review whose ref has a registered identity under the
authority journal and signed realization profile. The author needs
the `Comment` permission in that review branch's domain. The exact
anchor JSON described above also works for signed comments.

```sh
bimv review prepare-comment repository "$REVIEW_ID" --expected-head "$REVIEW_HEAD" \
  --transaction "$COMMENT_TRANSACTION" --text "Check the opening width." --anchor anchor.json \
  --domain "$DOMAIN" --policy "$POLICY" --action "$ACTION_ID" --user "$USER" \
  --credential "$CREDENTIAL" --node "$NODE" --session "$SESSION"
```

Save the returned `local_review.body` and sign it with
`credentials sign-action` using the author's enrolled handle and the
returned confirmation digest. Submit the same text, anchor, review
head and transaction with the signed envelope.

```sh
bimv review add-signed-comment repository "$REVIEW_ID" --expected-head "$REVIEW_HEAD" \
  --transaction "$COMMENT_TRANSACTION" --text "Check the opening width." --anchor anchor.json \
  --project "$PROJECT" --domain "$DOMAIN" --trusted-root "$ROOT" \
  --trust-store account-trust --expected-policy "$POLICY" --action signed-comment.json
bimv review inspect-comment repository "$REVIEW_ID" "$COMMENT_REVISION" \
  --project "$PROJECT" --domain "$DOMAIN" --trusted-root "$ROOT" --trust-store account-trust
```

The signed intent binds the exact text, anchor, opening proposal,
review branch identity, parent event and transaction. BIMopen Versions records
the comment revision and signed envelope atomically. The command
checks the expected policy, enrolled author and device before accepting
a fresh event. Ordinary review history displays the comment and its
evidence identifiers. Use `inspect-comment` to verify historical
authorship against the independently trusted policy. Later revocation
blocks fresh comments and preserves prior authorship. Exact retries
return the existing revision and report current eligibility separately.

### Transfer a signed comment offline

Use two complete local replicas of the same project that already
share the review opening, original parent event, review branch
identity and applicable authority history. Each replica independently
pins the project authority in its account trust store.

```sh
bimv review export-comment sender.bimv "$REVIEW_ID" "$COMMENT_REVISION" comment.json \
  --project "$PROJECT" --domain "$DOMAIN" --trusted-root "$ROOT" \
  --trust-store sender-trust
bimv review import-comment recipient.bimv comment.json \
  --project "$PROJECT" --domain "$DOMAIN" --trusted-root "$ROOT" \
  --trust-store recipient-trust
```

The version-1 JSON packet carries the original revision ID, parent,
transaction, text, anchor, signed policy and envelope. Its size limit
is 256 KiB. Export verifies historical authorship and creates a new
path. Import verifies the signature and known policy, reconstructs the
original revision ID and publishes the comment and envelope atomically.
It leaves the model branches intact. Exact retries return the original
revision.

Before importing, use `review inspect-comment-packet REPOSITORY PACKET`
with the same authority arguments. It verifies historical authorship
and the exact source revision, then reports the expected parent and
observed local discussion head and status. It also reports whether the
source author remains eligible under the verified policy presented by
this replica, at its observed policy checkpoint. The decision concerns
the source only. The recipient still needs a separate authorized
attachment and the writer must recheck the current decision. The exact
receipt flag distinguishes a
previously recorded request from one that still needs attention, even
when the discussion has advanced. It reports local retention and does
not prove current admission or importer attribution. This leaves repository history and
refs unchanged. The independent account trust floor can advance.
A matching parent is an observation, not admission. Import still
checks the current branch and policy in its writer.

For a first import, the recipient must still be at the expected review
head and policy. Divergence, missing predecessors or a later known
policy prevent fresh activation. A packet from an older policy remains
historical evidence. The legacy `import-comment` path records no verified
importer attribution. When recipient accountability is needed,
`prepare-comment-import` verifies the original author's signature at
the exact retained signing policy and reconstructs the source revision
ID before creating a separate action for a user with `Import` permission.
Preparation requires the local discussion to be at the original parent or
at the exact comment revision awaiting attribution. Preparation also
requires the packet policy to remain current and the independently enrolled
trust checkpoint to be in the repository lineage. Preparation does not
advance the account trust floor. Retry a completed
import with the original signed action.
The import rechecks current policy and publication preconditions.
Sign it with the normal explicit-confirmation flow, then use
`import-comment-attributed`. BIMopen Versions appends the original comment and a distinct
attribution event in one durable write. The original author signature and
revision remain unchanged; the new event links the exact source revision and
signed content to the recipient's signed action. Exact retries return the
retained attribution. General signed replica synchronization remains separate work.

### Attach an offline comment to a divergent discussion

Inspect the packet first and copy the observed open discussion head.
Run `review prepare-comment-attachment REPOSITORY PACKET --expected-head HEAD
--transaction TRANSACTION` with the authority and recipient actor
arguments. Confirm and sign its returned action body. Then run
`review attach-comment REPOSITORY PACKET --action SIGNED_ACTION` with
the same independently enrolled authority. The saved event keeps the
original packet and attributes the recipient separately. If the
destination head or policy advances before confirmation, prepare a new
action. For a lost successful response, retry with the exact original
packet and signed action. A test attaches a comment under a later
compatible policy, then restores the repository, revokes the original
author and repeats the accepted request. The original receipt and both
historical signatures remain verifiable. Attachment leaves the model
branch heads in place. Closed or presently ineligible comments can still
be inspected as signed packets.
Add `--output PACKET` to `review inspect-comment-packet` to retain a
historically verified packet as a separate evidence file. The command
uses a new output file and does not add an event to the discussion.
Use `review inspect-comment-attachment REPOSITORY REVIEW REVISION` with
the authority arguments to verify both historical actions at a retained
attachment revision. Add `--output PACKET` to save the original packet
to a new file without overwriting an existing file.
Use `--bundle-output BUNDLE` to save both signed actions in one file.
`review attach-comment REPOSITORY BUNDLE --bundle` with the authority
arguments applies the exact attachment on a compatible replica. The
recipient action binds the expected discussion head and policy. A
repeat of the same attachment returns the retained revision.


### Retain a signed approval

This path uses an open review with an exact candidate, the repository
authority journal and registered branch identities. In the current
local workflow, prepare the proposal while the repository uses LocalDraft
and then explicitly activate signed realization with bindings for all
existing refs. The source and destination must belong to the same
registered authority domain. The reviewer needs the independent
`Approve` permission and an enrolled user credential.

Prepare the unsigned action and inspect the returned confirmation
digest. Save the `local_review.body` object to use with the existing
signing command. The validation inputs identify a caller-supplied
validation profile and the SHA-256 of its external report.

```sh
bimv review prepare-approval repository "$REVIEW_ID" --expected-head "$REVIEW_HEAD" \
  --domain "$DOMAIN" --validation-profile "$VALIDATOR" --validation-report "$REPORT" \
  --policy "$POLICY" --action "$ACTION_ID" --user "$USER" --credential "$CREDENTIAL" \
  --node "$NODE" --session "$SESSION"
bimv credentials sign-action repository --project "$PROJECT" --domain "$DOMAIN" \
  --trusted-root "$ROOT" --trust-store account-trust --expected-policy "$POLICY" \
  --handle reviewer.json --node "$NODE" --body action-body.json \
  --confirm "$CONFIRMATION" --output signed-approval.json
bimv review retain-approval repository "$REVIEW_ID" --expected-head "$REVIEW_HEAD" \
  --validation-profile "$VALIDATOR" --validation-report "$REPORT" \
  --project "$PROJECT" --domain "$DOMAIN" --trusted-root "$ROOT" \
  --trust-store account-trust --expected-policy "$POLICY" --action signed-approval.json
```

The signature binds the registered branches, exact source, destination,
base and candidate, and validation profile. Its validation commitment
also binds the project, review ID, immutable opening and declared report
digest. A comment changes the expected review head without changing
that opening. A distinct review or validation report requires a fresh
signature. BIMopen Versions verifies the native revision closure, independently
retained policy floor, confirmation, signature and reviewer permission.
It checks the review, model heads, branch identities and policy again
before retaining the evidence. Semantic validation of the external
report and protected publication are separate.

The signed action remains available as historical evidence after a
revocation or model change. An exact retention retry checks the current
observed context and eligibility again before returning success.

### Prepare and inspect signed publication evidence

Use `review prepare-publication` to select retained approval action IDs
and prepare the publisher's unsigned `Publish` action. Supply the
same review, validation digests and trust inputs as for approval.
Use the publisher's user, credential, node, session and action IDs.

```sh
bimv review prepare-publication repository "$REVIEW_ID" --expected-head "$REVIEW_HEAD" \
  --validation-profile "$VALIDATOR" --validation-report "$REPORT" \
  --project "$PROJECT" --domain "$DOMAIN" --trusted-root "$ROOT" \
  --trust-store account-trust --expected-policy "$POLICY" --approval "$APPROVAL_ACTION" \
  --action "$PUBLISH_ACTION" --user "$PUBLISHER" --credential "$PUBLISHER_CREDENTIAL" \
  --node "$NODE" --session "$SESSION"
```

Save `local_review.body` and use `credentials sign-action` with the
publisher's handle and the returned confirmation digest. Then inspect
the signed publication with the same context and approval IDs.

```sh
bimv review inspect-publication repository "$REVIEW_ID" --expected-head "$REVIEW_HEAD" \
  --validation-profile "$VALIDATOR" --validation-report "$REPORT" \
  --project "$PROJECT" --domain "$DOMAIN" --trusted-root "$ROOT" \
  --trust-store account-trust --expected-policy "$POLICY" --approval "$APPROVAL_ACTION" \
  --action signed-publication.json
```

Repeat `--approval` to select additional retained actions. BIMopen Versions checks
each distinct reviewer's identity, approval context and current
eligibility. The publisher requires the separate `Publish` permission
and explicit confirmation. The publisher signs the candidate, expected
destination, approval-set commitment and validation commitment. Changes
to the review head, selected approvals or expected policy require a new
publisher signature. Reordering the same approval IDs has no effect.

This checks the caller's selected evidence and leaves model refs and
the action journal intact. The authority floor can advance in the
account trust store as usual. Approval thresholds, branch protection
and a writer that applies approved publication remain separate.

## Executed two-replica archive transfer

On Linux x86-64 at source commit `7ba79bb`, two fresh local repositories
independently archived the same BIMopen 2027 Casa baseline and produced
the same revision. The sender then archived a previously exported edit
of that model. Exact archive comparison showed seven changed rows:
one element, one geometry-cache row, one index row, two metadata rows
and two type rows.

The portable delta contained 91,958 bytes in 67 chunks. The receiver
stopped after the first chunk. Early import refused without changing the
destination storage witness. A separate command received the remaining
66 chunks, and import then succeeded with the sender artifact and
manifest removed. The recipient retained the edited revision under its
received reference, left its main branch at the baseline, and reported
the same changed addresses and value commitments as the sender.
An exact retry inserted no objects or references and left the witness
unchanged.

Exporting the edited revision from the recipient produced a native
container that the sender reimported with a zero-byte spool as an
unchanged projection. Neither input file's checksum changed.
This qualifies the local resumable transfer and record-exact archive
round trip for this model pair. Native editor capture, permanent
identity and semantic integration remain open.

## Executed offline bootstrap from a Garden bundle

On Linux x86-64 at source commit `f46222c`, a sender archived the
BIMopen 2027 Garden sample and published its exact head. A separate
recipient initialized the same project and an empty catalog without
importing a model or sharing a baseline. The sender created a
47,519,996-byte full-history bundle. With the sender repository moved
out of its original location, the recipient imported the bundle against
its expected catalog head and the checksum reported by the sender.

The recipient acquired one received reference and 2,844 objects without
moving an ordinary model branch. The identical import retry reused its
receipt and inserted zero objects, references or transactions. Repository
verification passed. A single-pass native export reconstructed all
1,417 native rows from the received revision. Reimport of that file
against the received revision on an explicit local branch reported no
changes. The original Garden file retained its SHA-256 checksum.

The default exchange export refused this sample with
`inspection object bytes` and published no file. The largest native row
is 25,880,624 bytes, above the default maintenance limit of 16 MiB plus
framing. A reviewed `--max-object-bytes 33554432` on `exchange export`,
`exchange import` and `verify` was sufficient for this archive.
Choose a limit appropriate to the largest encoded object in the project.
The import was from a local file and did not verify an SSH connection or
a two-user live editing workflow.

## Executed two-way Casa exchange across executable targets

At source commit `039dbb7`, a native Linux x86-64 executable archived
a BIMopen 2027 Casa baseline and exported a 358,809-byte full-history
bundle. A separate Windows x64 GNU executable running under Wine 11
imported it into an empty model repository. It explicitly forked a
working branch at the received revision, archived a previously exported
edit of Casa and returned a 457,019-byte bundle. The only history
transport was the two bundle files.

The Linux replica verified the return bundle and left its main branch
at the original revision. The two executables reported the same seven
modified native rows, with no additions or removals. Repository
verification succeeded on each side. Repeating the return import with
the exact same request inserted no objects or references. The received
revision reconstructed all 823 native rows, and reimporting that
reconstruction against the received revision found no changes. Both
original sample checksums were preserved.

This verifies the offline archive exchange contract across these two
executable targets with an already exported model edit. It uses a
Windows compatibility layer and does not qualify native Windows
runtime, live editor capture or semantic merge.

## Executed replay onto an offline received branch

An editor-service regression uses two independent native repositories
with the same structured baseline. The remote replica makes two
competing record edits and one independent edit. The receiver imports
a model-only delta from its complete cache after the sender repository,
wire artifact and manifest have been removed.

The Rust editor client starts a replay of local work onto the pinned
received branch, resolves both conflicts, applies the replay and
reopens the service before publication. Publication moves only the
working branch. The candidate has the received revision as its parent
and preserves the independent remote record alongside the resolved
local records. The received ref and original source archive retain
their exact previous tips. An exact publication retry reuses its
saved receipt. This qualifies structured records through the editor
protocol with synthetic data. BIMopen host capture and semantic
validation are separate requirements.

## Full acceptance targets

These are the full workflow targets, not a list of universally completed checks. The executed local subset and remaining platform/durability gates are recorded in implementation status.

- A real exported building model completes import, local version save, history lookup, branching and export without editing the original.
- A no-change independent reload produces no element differences; header/resource-only changes are still detected.
- Advertised native versions and migration pairs preserve their declared round-trip/unknown-data guarantees; unsupported future edits or conversions fail explicitly without rewriting history.
- An edited supported object retains identity and produces a meaningful change summary.
- Concurrent new objects with the same native numeric ID are detected and never silently conflated.
- Edit/edit, edit/delete, identical edits and coupled-reference cases produce the documented integration results.
- Saved and recovered-working imports behave predictably and retain the chosen state.
- Blob/family/unknown supported records and large-payload boundaries are checked explicitly.
- Complete offline exchange and interrupted-import cleanup are verified before claiming a two-person collaboration workflow.
- A visible demonstration distinguishes delivered adapter/CLI behavior from planned editor overlay integration.

See [implementation status](IMPLEMENTATION.md), [open contracts](OPEN-QUESTIONS.md), and [acceptance scenarios](ACCEPTANCE.md). This sequence changes delivery priority; it does not remove the long-term collaboration requirements or close their unresolved contracts.
