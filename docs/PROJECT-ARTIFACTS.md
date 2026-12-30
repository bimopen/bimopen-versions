<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Project artifacts and format viewers

Status: **accepted product direction; architecture and implementation remain
open**. BIMopen Versions should manage a project that contains several kinds of
versioned artifact, not only one model projection. Examples include models,
drawings, reports, images, bills of quantities, README files and licenses.
Each supported format may provide a read-only viewer for its artifact.

## User experience

The project home should present a navigable list grouped by useful categories,
such as **Models**, **Drawings**, **Documents**, **Images** and **Other files**.
Selecting an item opens its format viewer at the exact revision selected in
the project history. A README and other Markdown files can use a built-in
viewer. Other formats can provide a viewer through their adapter or host
application. If no viewer is available, BIMopen Versions should still show safe metadata
and offer exact-byte export where authorized.

The list should show human-readable names and useful format descriptions. Raw
record addresses, content hashes and storage chunks belong under technical
details. Related files discovered by a BIM adapter and independently managed
project files should be distinguishable in the interface.

## Versioning boundary

The core must retain stable project-relative names and enforce each
artifact's content contract. Opaque files retain exact bytes, and structured
adapters retain exact projected records. Format adapters own parsing,
identity, semantic description, validation and viewer capabilities. A format viewer receives an immutable artifact
snapshot bound to its project revision; it must not silently display a newer
working copy. Adapters may expose exact file previews, structured scenes,
page or sheet navigation, and correspondence metadata, with each capability
declared explicitly.

Text and binary comparison are different capabilities. Generic text files can
show bounded line differences. Opaque binaries can show exact size, digest and
bounded byte or chunk differences. An adapter may provide richer semantic
comparison only when it can identify corresponding content; BIMopen Versions must not
infer that changed bytes represent a changed building element. Merging
independent project paths can be automatic when unambiguous. Conflicting edits
to the same opaque file require an explicit choice or a format-specific
resolution proposal; no binary merge should be applied automatically.

Markdown, HTML-like documents, images and adapter previews are untrusted
project data. Built-in viewers must prevent script execution, path traversal,
and implicit network requests. Adapter viewers must state their isolation and
resource limits. A missing or rejected viewer must not affect stored bytes or
revision history.

## Recommended project revision model

BIMopen Versions should have one project history whose immutable revisions can reference
multiple named artifact roots. Each root declares its format adapter and
version. A project revision can then update a report or image while preserving
the model root, or update model and documents together in one reviewable
change. Branches, exchange, backups and review proposals continue to address
exact project revisions, so a participant can reproduce the complete
artifact set at that point in history.

This requires a versioned project inventory and rules for composing artifact
roots. The current declaration binds one projection, and the current opaque
workflow versions one whole file per branch. Review migration and compatibility
before changing the persisted format. The existing model revision encodings
remain the compatibility baseline.

An artifact adapter should declare at least its stable format identifier and
version, content and identity guarantees, safe display metadata, available
viewer/comparison capabilities, applicable resource bounds, and the versions
of its persistent projection readers. Names and media types supplied by an
adapter are descriptive; they must not be used as proof of content validity.

## Proposed first multi-artifact profile

Keep one project branch and revision history. A revision pins a complete
ordered inventory of named artifacts. Each entry binds a stable artifact
identifier, a canonical display path, a versioned adapter declaration and
an immutable content root. A file can retain its identity across an
explicit rename; path spelling and content equality are insufficient
evidence of identity. An opaque artifact root retains exact file bytes.
A structured artifact root retains the adapter's exact record projection,
with container reconstruction governed by that adapter.

Separate the project inventory from artifact payload trees. This lets a
README update reuse the model root, and lets a model save reuse every
unchanged file. A partial update still commits one complete inventory root
and one project revision. A viewer looks up a path in that revision, pins
the entry it resolves and then reads the artifact. A page must never resolve
a path against a branch again after it has started loading.

| Design | Consequence |
|---|---|
| One ordered project inventory with typed edges to artifact roots | A single revision can pin model and deliverables together. Unchanged roots are shared. Backup, verification and sparse exchange must follow and bound the typed edges. |
| One flat model tree with artifact-scoped record namespaces | Existing native tree walkers can reach all records. Composition must handle per-artifact declarations, slot replacement and existing adapter lookup rules. A rename must not rewrite payload addresses. |
| Independent artifact branches with a project checkpoint | Each artifact can advance separately. A usable project checkpoint still needs an atomic completeness rule and independent branch movement complicates project review and offline reconciliation. |

The first design is recommended because an existing model adapter can
retain its namespace, keys and declaration unchanged. A commitment stored
as bytes inside an ordinary record is not a traversable storage edge.
If the inventory provides typed edges, the verifier, delta planner,
intake, backup, restore and reachability accounting must share the same
typed edge reader before this profile can write project revisions.

### Initial merge and compatibility rules

- Derive a common ancestor from the project DAG. Compare only changed
  inventory entries when equal subtrees can be skipped. Use the artifact
  roots pinned in the selected base and endpoints; do not infer an
  artifact's base from timestamps or unrelated per-file heads.
- Preserve independent changes to different artifacts when the resulting
  paths are unique. Identical choices converge. Concurrent edits to one
  opaque artifact, delete/edit, incompatible renames and destination-path
  collisions require explicit decisions. A structured adapter may produce
  a candidate only for compatible declarations and identities, with its
  declared semantic validation status carried into the project result.
- Treat two plausible merge bases that disagree about an affected artifact
  as explicit ambiguity until an approved base-selection rule exists.
  Record review comments against exact project revision and artifact
  identity. An optional location is meaningful only in the selected
  artifact snapshot and viewer schema.
- Leave existing revision and declaration encodings readable. Move a
  single-artifact branch to the new profile by an explicit transition that
  assigns its first project path and records the existing retained root.
  Keep the original revision IDs, signatures and full old history.
  Older readers must report an unsupported profile rather than interpreting
  an inventory as a model. An existing remote clone may require a compatible
  reader before it can consume a new project revision.

### Path and viewer rules to settle before the write format

The proposed path input is normalized UTF-8 with forward-slash relative
segments. Preserve display spelling and reject collisions under a fixed,
versioned case-insensitive comparison. Reject absolute paths, empty segments,
dot segments, control characters, host-reserved names and ambiguous trailing
characters. Materialization must resolve inside a selected output directory
without traversing symlinks or replacing existing files by default.
Decide the exact comparison algorithm, reserved names and independent
segment, total path and inventory limits before defining canonical bytes.

#### Proposed portable path policy for the first profile

Use a versioned, platform-independent policy for new inventory entries.
Keep the display path in Unicode NFC. Compare sibling names by applying
Unicode default full case folding and then NFC, using a fixed Unicode
version recorded by the profile. Validate every implied directory as
well as the leaf name. A case-only rename updates the display spelling
of the same artifact. Two different spellings of a shared directory
in one revision require an explicit choice.

Reject backslashes, ASCII control characters, the portable Windows
forbidden characters and segments ending in an ASCII dot or space.
Check Windows device names case-insensitively before the first dot,
including the documented superscript digit aliases. Reject absolute
paths, empty segments and dot segments before constructing the key.
Keep artifact identity independent of the comparison key.

| Input in one revision | Proposed result |
|---|---|
| `Docs/README.md` and `docs/notes.md` | Directory spelling conflict. |
| `reports` and `reports/takeoff.csv` | File versus directory conflict. |
| `Plans/Café.png` and the decomposed spelling of the same name | One canonical key. |
| `Images/Straße.png` and `Images/STRASSE.png` | Case-fold collision. |
| `Plans/AUX.pdf` or `Plans/COM¹.txt` | Reserved device name. |
| `plans/roof.png` renamed to `plans/Roof.png` | Same artifact identifier with updated display spelling. |

Proposed starting bounds are 64 segments, 255 UTF-8 bytes per segment
and 1,024 UTF-8 bytes per path. Apply the same byte bounds to the folded
key, because folding can expand a segment. Bound inventory entries and
total encoded inventory bytes separately from payload and viewer limits.
A portable inventory key is not a guarantee that every local path can
be materialized. Preflight the selected destination, including actual
filesystem name and path limits, and use no-replace operations at
publication. A failure leaves the retained project revision readable.

Before adopting this policy, choose the fixed Unicode version, the
inventory entry and byte caps, and whether a conflicting imported name
requires an explicit rename or a reversible mapping. The initial
recommendation is an explicit rename recorded by the importer, with
the original name shown to the user. Confirm these choices before
adding a persistent writer.

Start with the existing text, Markdown, PNG, CSV and exact-download
capabilities. Add other viewers only with explicit media validation,
decode limits and isolation. A structured scene cache is derived from
the exact artifact root and generator information. A preview failure
leaves the retained artifact readable and eligible for exact export
where its adapter supports it.

### Qualification gates

1. Preserve a model, README, license, drawing and report in the same project
   revision. Update one auxiliary file without rewriting unchanged payload
   roots. Open each original version through a pinned project revision.
2. Exercise independent offline edits, rename/edit, delete/edit and
   colliding paths. Confirm that unresolved choices and incomplete
   validation are visible and prevent an unattended merge where required.
3. Export, interrupt, resume and restore a revision with several artifact
   roots. Omit a required dependency in a negative fixture and verify that
   nothing is published. Repeat with a large model and many small files
   while measuring peak memory, inventory paging and transfer size.
4. Reopen legacy single-artifact history alongside a new project revision
   and verify exact old exports, receipts and signatures. On supported
   hosts, reject path escape and canonical name collisions before writing
   any output files.

## Licensing

Each project chooses the license for its own artifacts. BIMopen Versions must preserve any
license files and their history without applying BIMopen Versions's software license to
the hosted project contents. A viewer may display declared license metadata,
but it must not invent a license when the project has not supplied one.

## Decisions required before implementation

1. Should every branch revision pin a complete set of artifact roots, with
   unchanged roots shared immutably, or should each artifact have an
   independent branch reference and an explicit project checkpoint combine
   them? The recommendation above is a shared project revision, but the
   ancestry and merge consequences need review.
2. Which path normalization, case-collision, Unicode and rename rules are
   portable across supported operating systems?
3. Which viewers belong in BIMopen Versions, which in format crates, and which remain in
   host applications? What sandbox and network rules apply to third-party
   viewers?
4. Which built-in formats are first: Markdown, plain text, common images, PDF,
   or another order based on the first users' files?
5. How should comments anchor to files, lines, pages, sheets, model elements
   or a combination, and what remains readable when an adapter is unavailable?
6. What byte, file-count, path-length, decoded-memory, preview and work limits
   apply to a project containing large drawings, image sets or reports?

## Current implementation

The core opaque adapter versions, compares and restores exact bytes for
one file. The local WebUI opens a standalone opaque README, license, text,
PNG or CSV at an exact saved revision. It supports formatted Markdown with tables and a source view,
side-by-side PNG comparison, bounded CSV tables and exact downloads for
opaque files. The project still has a single model or file projection.
Archive reference rows preserve external paths and metadata as records;
they do not automatically retain the referenced files. The [adapter
contract](ADAPTER-CONTRACT.md), [opaque file workflow](OPAQUE-FILES.md) and
[local web viewers](LOCAL-WEB.md) describe the implemented boundaries.
