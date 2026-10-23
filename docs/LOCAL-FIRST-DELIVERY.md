<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Local workflow delivery priority

GitB's next usable milestone is a BIMopen-oriented local workflow: save a version, inspect history, create a branch, compare changes, and integrate compatible work with explicit conflicts. One or two users must be able to exercise that workflow without a voter cluster or mandatory signing. Existing unattributed drafts already provide the local starting point; distributed consensus remains planned, not implemented.

Keep the implemented signing and independent host-trust interfaces. Further authentication and consensus expansion follows the demonstrated local workflow. The separately documented model-history corruption gap remains a release blocker for a stable-storage claim, even while an experimental adapter and comparison workflow are developed.

## Delivered initial subset

The experimental [native-record adapter](BIMOPEN-ADAPTER.md) now imports exported version-2 copies, retains complete supported raw rows in local history/branches, compares native element envelopes, and writes new native files without overwriting originals. CLI import/history/diff/export, two actual-copy round trips, bounded malformed-input tests and portable compilation checks have executed.

This is the first subset of the milestone below. Archive import/export preserves both saved rows and the working journal; saved/recovered selection currently changes only the element comparison projection. A separate [local integration workflow](LOCAL-INTEGRATION.md) now retains three-way whole-record conflicts, decisions and atomic target/completion publication. Stable lineage/identity mapping, complete recovered-state materialization, qualified semantic integration and editor overlays remain unfinished. Native version-2 codec support does not qualify future versions or migrations.

## Verified integration boundaries

The following observations describe the currently inspected BIMopen implementation, not a frozen native format or permanent table layout. The `.bimopen` format is evolving. Its current foundations require explicit adapter handling:

- Native element identifiers are document-local `u64` counters. Existing objects keep their numbers during ordinary edits, but disconnected copies can allocate the same number, and restoring an editor undo snapshot can reuse a number for a different newly created object. Treat concurrent-add and delete/recreate ambiguity conservatively; numeric equality alone does not establish permanent object identity.
- `Document::changes` compares two copy-on-write snapshots by allocation identity in a linear map walk. It is non-destructive, but it is neither a persistent event feed nor a semantic comparison of independently loaded files. Independently loaded equal records need content-based comparison.
- The native project description has no persistent global project UUID. Establish an explicit GitB project/lineage binding outside originals; filenames and descriptive names cannot establish it.
- Loading older documents can add defaults or migrate values. Retain raw source preimages and make any normalization versioned and visible.
- Project header changes are separate from element changes. Units, project parameters, view settings, drawing order, documentation and allocation counters must also be retained and compared.
- The native database separates elements, types, views, metadata, blobs, families and a working journal. The journal retains current unsaved changes and is cleared by save/discard; it is not an append-only version history.
- Native project opening can request write access, and project-object cleanup can discard the working journal. Inspection must operate on an explicitly exported/quiescent copy or a qualified read-only snapshot; originals must remain untouched.
- JSON document conversion does not preserve all database-only blob/family records. A complete adapter must retain those records and unknown supported opaque data, not only the document's visible elements.
- Some imported geometry is inline in element payloads. Large records require a qualified resource/chunk mapping or an explicit bounded rejection. Never truncate content to fit GitB's current signed-edit limits.
- Native blob keys are not GitB cryptographic commitments. Preserve the original key mapping and hash the actual retained bytes with GitB's own content identity.

The current undo representation already shares element payloads through `Arc`, while document snapshots clone their maps and header collections. Replacing undo storage with GitB needs a separate latency, grouping, cancellation and memory qualification; a persisted version is not automatically one editor undo step.

## Evolving native formats

The `.bimopen` file format is not final. Keep native layout, table names, encoding and migrations inside versioned adapter codecs, outside GitB's format-independent history and integration engine. The logical integration boundary represents element identity, properties, relationships, document context, resources and changes; it must not depend on today's database layout or `Document::changes` implementation.

Each imported version must retain an adapter manifest identifying the source format/version, adapter/normalization version, source identity scheme, explicit project/lineage binding and supported read/write capabilities. A future native UUID scheme must be mapped explicitly to retained GitB identities rather than changing historical object identity by accident. An adapter projection is versioned data; decoding the same source through a different normalizer is not automatically the same canonical content.

Retain original supported source preimages and resource mappings. Reading a historical GitB version uses the recorded compatible decoder; exporting it to a newer native format is a separate explicit conversion into a new file. Conversion must not rewrite earlier commits, content identities or signed evidence. If migration changes the logical model, represent that change and its provenance in a new version.

Separate capabilities for exact archival preservation, object-level inspection/comparison, qualified integration, and writing a particular native version. An unknown newer format may be archived as opaque original bytes where explicitly supported, but that does not imply object-level collaboration or safe native export. Refuse unsupported edits/exports and incompatible cross-version integration explicitly; never guess a schema, silently discard unknown data or convert everything to a mesh.

Qualification must cover every advertised read/write version and migration pair, including added/removed fields, unknown records/resources, identity-scheme changes and independent reloads. Preserve old-version round trips where claimed. Coordinate a logical adapter/change interface with BIMopen as its implementation evolves; a stable GitB interface does not require freezing its native file format.

## First adapter milestone

Implement a GitB-owned Rust adapter operating on exported copies. It must identify the supported native schema, read one consistent snapshot, preserve complete supported table records and produce an exact manifest of retained content. The initial archive preserves both saved rows and the working journal. Separate saved/recovered materialization choices require further qualification; the current state selector applies only to element comparison.

Element identity must span the native element/type/view table placement: moving an existing element between those tables must not silently create a new object. Raw table records still need separate namespaces. Reject ambiguous duplicate element IDs and preserve the mapping to native identifiers.

The first comparison reports additions, modifications and deletions by element, plus separate header/resource changes. Exact bytes and content hashes establish unchanged data across independent loads. Model-aware summaries can identify supported object kinds without claiming complete semantic merge or dependency validation.

Export creates a new materialized project file and never overwrites the source. The delivered no-edit raw-row round trip preserves supported records, header, resources and the working journal. A future selected-state materializer must separately qualify its preservation and recovery semantics. Unsupported schemas or unpreservable records fail explicitly.

## Local integration milestone

An experimental record-level subset is implemented in [local integration](LOCAL-INTEGRATION.md): verified common ancestry, preserved alternatives and decisions, and explicit unvalidated finalization. Dependency/reference validation and permanent identity qualification remain unfinished. The full milestone requires:

1. Apply changes made on only one side when their recorded preconditions still hold.
2. Recognize identical changes to an established base record. Equal bytes alone cannot resolve ambiguous independently created object identities.
3. Retain edit/edit, edit/delete and concurrent-add identity collisions as explicit persistent conflicts.
4. Reject materialization while required conflicts or known broken references remain unresolved.
5. Record the selected resolutions and their provenance in the new version.

Do not equate record-level non-conflict with semantic compatibility. Host/type/material/view relationships and document-wide settings can couple different elements. Field-aware automatic merging follows qualified identity and dependency rules; it is not implied by this initial workflow.

## Visible result and offline exchange

Expose comparison data suitable for an editor overlay: added, changed and removed elements, with before/after identity and content references. Removed objects need their previous geometry for a visible comparison. The adapter/CLI can deliver this data before an editor integration exists; a colored BIMopen view requires a separate editor change and must not be advertised as implemented prematurely.

Follow with bounded verified bundles for a shared folder or removable drive, retaining the complete supported repository history and referenced content. Importing bytes, selecting a branch and integrating work remain separate actions. A network service, a public endpoint and a voter cluster are not prerequisites for the first local demonstration.

## Acceptance evidence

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
