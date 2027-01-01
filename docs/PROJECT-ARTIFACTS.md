<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Project artifacts and format viewers

Status: **accepted product direction and shared revision boundary; the
persistent profile and implementation remain open**. BIMopen Versions should manage a project that contains several kinds of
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

## Accepted project revision model

BIMopen Versions uses one project history for the complete artifact set.
Each new multi-artifact revision pins a complete inventory of named artifact
roots, reusing unchanged roots. Each root declares its format adapter and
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

The shared project revision is the accepted boundary. The first design is
the recommended encoding because an existing model adapter can
retain its namespace, keys and declaration unchanged. A commitment stored
as bytes inside an ordinary record is not a traversable storage edge.
If the inventory provides typed edges, the verifier, delta planner,
intake, backup, restore and reachability accounting must share the same
typed edge reader before this profile can write project revisions.

### Accepted inventory layout direction

Use a content-addressed directory tree. Each project revision pins the
root directory. A directory contains its immediate children, ordered by
the portable name key. An entry binds the display name to either a child
directory or an artifact descriptor. The descriptor binds the artifact
identity, adapter declaration and immutable payload root. Paths are
resolved from the directory edges. An explicit rename preserves artifact
identity and can reuse the same descriptor and payload.

Updating a file replaces its descriptor and the directory objects from
its parent to the root. Unchanged directory and payload objects remain
shared across revisions. Incremental exchange can skip an unchanged
subtree when the receiving replica has already verified that root and
its closure. Verification still follows all required typed edges when
establishing a new complete replica.

Measure updates, inserts, deletes and renames in deep, mixed and wide
directories, including 100,000 sibling entries. A direct directory
object can become expensive when a single folder contains many entries.
Measure object size, rewrite bytes, verification work, sparse transfer
and peak memory before choosing entry limits or an internal paging
representation. The persistent encoding and portable name policy
remain open.

The core's in-memory directory type orders entries by caller-supplied
keys, distinguishes directory from artifact targets and rejects
duplicate keys and invalid single segments. It enforces caller-selected
entry and name byte limits. Standalone experimental encoding uses a
distinct versioned prefix and explicit target kinds. Its reader bounds
input before allocation and rejects invalid text, unordered or duplicate
keys, malformed target kinds and trailing bytes. Portable keys remain
caller-supplied. Repository readers and writers do not use this encoding.

### Persistent profile direction

Following the commit and tree model used by Git, the first revision
with an inventory has the preceding revision as its parent and pins a
complete new root. A reader must recognize the repository capability
before it interprets a new envelope. Existing revision IDs continue to
identify their original bytes.

The first production profile uses a project revision envelope with
a required directory-root commitment and the existing project,
transaction, ordered parent and request fields. A directory can be
empty. Revision parents can include legacy model revisions.
Directory and artifact edges belong to content verification. Only
revision parent edges belong to ancestry.

| Object | Committed data | Verified outgoing edges |
|---|---|---|
| Project revision | Project, transaction, request, ordered parents, directory root and message | Revision parents and one directory root |
| Directory | Immediate child names in canonical key order, each with a target kind and ID | Child directories and artifact descriptors |
| Artifact descriptor | Stable artifact identity, existing adapter declaration and payload root | Existing adapter record tree, if present |

Reuse the existing canonical declaration codec. Check its project and
the declared reconstruction contract at the artifact boundary. A
descriptor need not contain the physical project path. An explicit
rename can therefore reuse the exact descriptor. Introduce stable
artifact identity through an explicit creation or migration operation.
Leave the byte representation and uniqueness scope of that identity
open until they can be checked against offline creation and duplicate
root reuse.

Use an explicit repository capability marker before writing any new
object kind. Keep read support for existing linear and DAG envelopes
and their existing exact encodings. Gate all native authority roles
independently. The first operational writer may target local draft
repositories after qualification. An authority role whose full
verification and publication paths are unavailable must refuse the
activation. Activation must preserve every existing ref and historical
object. A branch moves to the inventory representation only when an
explicit transition commits the first directory root and a legacy
parent together.

Proposed qualification order:

1. Decode and inspect the new objects under explicit limits. Reuse the
   typed edge reader for selected and full verification.
2. Integrate sparse delta, staged intake and backup/restore. Exercise
   old parents and shared payloads. Require immutable reader support at
   both ends and reject a missing or wrong-kind dependency before any
   received ref moves.
3. Enable an explicit local draft writer only after the preceding
   checks pass. Exercise crash recovery at the object and ref
   publication boundaries. Leave the existing model commands valid
   for branches whose heads still use legacy envelopes.

The experimental transaction fixture verifies object staging and head
publication in an isolated database. It shares the directory codec and
walker with the core prototype. It does not activate a native
repository profile or exercise transport.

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

### Locale-independent identity and localized display

The project path key must match across clients regardless of operating
system, display language or machine locale. Use the same versioned default
folding on every client. Locale-sensitive collation may sort presentation
labels when it is independent of inventory traversal. Persisted keys,
collision checks and pagination cursors use the canonical order. Preserve
the spelling and script of display names, including bidirectional text.
A localized error should show the conflicting paths as isolated user text
and carry a stable error code for the host application.

Qualification should cover the 15 current BIMopen locale catalogs,
including the Arabic right-to-left layout, both English and Chinese
variants, and the supported European and East Asian scripts. Separate
cases for Unicode path equivalence, display and keyboard interaction,
translated diagnostics, and materialization on native filesystems. A
portable key agreed by every client still requires native checks at export
for destination-specific name and path limits.

An independent local reference check used Unicode 16.0.0. The Python
default folding agreed with the 1,557 common and full mappings from the
local Unicode data for all 1,112,064 scalar values. NFC passed 19,965
conformance rows. Additional path examples covered composed accents,
German sharp S, Greek final sigma, a ligature and dotted I. The folded
UTF-8 length can exceed the display length: 100 capital dotted I
characters grow from 200 to 300 bytes. Both lengths need their own checks.
This verifies the proposed algorithm against one reference version.
The production Rust dependency and pinned Unicode version remain open.

An offline Rust probe compared ICU4X casemap and normalizer 2.4.0 with
the Unicode 16 reference on all 1,112,064 scalar inputs. The NFC, full
default fold and NFC sequence differed on 49 inputs, all unassigned in
Unicode 16. The cached library therefore cannot implement the Unicode 16
key contract unmodified. This scalar comparison does not establish
equivalence on multi-character sequences or qualify either dependency
for production use.
A native Linux ext4 probe created distinct entries for each of the
case-only, composed-accent and sharp-S pairs that collide under the
proposed key. It also read back exact UTF-8 filenames in Arabic, Chinese,
Japanese, Korean, Czech, Polish and Russian. This confirms why import
needs portable collision checks even when the source filesystem allows
both names. It does not qualify the application exporter or other native
filesystems.

### Storage and transfer implementation sequence

The current native object codec has four kinds: blob, record-tree node,
linear revision and merge revision. A model revision root leads to a
record tree. The verifier follows node children and blob values with
explicit kind checks, and follows all revision parents. Ordinary blobs
are leaves even if their payload contains an object identifier. Storing
an inventory as a blob would therefore leave its artifact roots outside
the revision's verified closure.

| Existing path | Required change for typed artifact roots |
|---|---|
| `codec.rs`, `revision.rs` and `revision_graph.rs` | Define the new revision and inventory object boundaries after the profile is approved. Keep existing revision bytes and IDs. Graph walks still follow revision parents only. Inventory edges contribute to content closure, without becoming ancestors or merge bases. |
| `verification.rs` | Teach the selected and full walks the same typed edges. Verify each inventory entry and its declared root kind. Charge entry decoding and edge work even when several entries point to one already visited root. Keep the existing tree structure checks for payloads. |
| `replica_delta.rs` | Plan from verified closures using the existing selected verifier callbacks. Admit the new wire object kinds only with negotiated reader support. In the intake verifier, resolve dependencies against the staged objects and verified receiver base before publishing a received ref. Sorted object IDs do not imply dependency order. |
| `backup.rs`, `replica_inventory.rs` and `replica_intake.rs` | These paths already use full snapshot verification directly or during restore. Carry the profile capability through header checks, backup, restore and replica intake. Verify the destination before publishing it. A full table export containing a root is insufficient unless its linkage to the revision is checked. |
| Native adapters and WebUI | Resolve the artifact once from the selected project revision. Pass the pinned payload root to the adapter and page inventory entries independently of payload traversal. Keep old single-artifact entry points available for legacy revisions. |

Implement read and closure support before enabling a persistent writer.
Use the same small fixture graph across verify, sparse delta, full backup
and intake. It should include two revisions sharing an artifact root, two
different artifact entries using the same immutable payload, and a legacy
parent. For each storage and transport path, remove one required root or
replace its edge with a valid object of the wrong kind. The expected
failure is before any project or received ref becomes visible. A negative
fixture should include a blob that merely contains a valid root identifier,
so the test also checks that arbitrary bytes do not create new reachability.

Count distinct verified objects and bytes separately from inventory
entries and dependency edges. Measure a change confined to one report
against a large unchanged model. Report inventory bytes read, changed
and transferred, distinct payload objects visited, elapsed time and
peak memory. An unchanged payload must be reusable in a verified
incremental delta. A complete initial verification still has to read
the selected closure. The representation and budgets for a bounded
large-inventory traversal are part of the pending profile decision.

### Inventory layout experiment

A synthetic sizing experiment compared one sorted list with fixed pages of
128 entries and a flat directory of page roots. Each entry had a path
`reports/report-NNNNNN.tsv` and a 64-digit payload identifier. Objects
used compact JSON for the experiment. Changed bytes count only inventory
objects absent from the previous snapshot; model payloads, transport
framing and database overhead are excluded.

| Entries | Layout | Replace first payload root | Insert near start | Insert at end |
|---:|---|---:|---:|---:|
| 1,000 | Flat | 97,001 B | 97,098 B | 97,097 B |
| 1,000 | Fixed pages | 13,194 B | 97,882 B | 10,962 B |
| 10,000 | Flat | 970,001 B | 970,098 B | 970,097 B |
| 10,000 | Fixed pages | 20,081 B | 977,840 B | 9,313 B |
| 100,000 | Flat | 9,700,001 B | 9,700,098 B | 9,700,097 B |
| 100,000 | Fixed pages | 88,272 B | 9,776,734 B | 79,056 B |

Fixed pages reuse most objects for a payload replacement, but an early
insertion moves entries across every subsequent page boundary. Their flat
directory also grows with the inventory. Neither layout gives bounded
rewrite work for insertions. These are sizing results for an illustrative
encoding, without timing or memory evidence for the Rust implementation.

Prototype a persistent ordered radix index over canonical path segments
before selecting an encoding. The alternative is a balanced ordered tree
over canonical paths with deterministic page boundaries. Compare updates,
inserts, deletes, renames, listing and sparse exchange on the same fixtures.
The native record treap uses fixed-size element keys and its traversal
rules apply to record trees. Reuse its bounded immutable traversal
principles, and keep path ordering independent of artifact identity.
An inventory prototype may use disposable encodings until the path policy,
node bounds and compatibility rules are approved.

#### Compressed radix prototype

An in-memory prototype used the same sorted path fixture with a compressed
byte radix tree, ordered outgoing byte labels and 32-byte child digests.
Each node contained a bounded prefix, an optional synthetic payload
identifier and labeled child links. In these measurements the initial
tree was built through copy-on-write insertion. A deletion coalesced a
single-child internal node. Each cell below shows the count and total
encoded bytes of new distinct inventory objects relative to the original
root. The radix encoding differs from the compact JSON above, so the
object count and growth pattern are the primary comparisons.

| Entries | Replace first payload root | Insert near start | Delete middle entry | Rename middle entry to end |
|---:|---:|---:|---:|---:|
| 1,000 | 4 / 1,064 B | 3 / 469 B | 3 / 990 B | 5 / 1,105 B |
| 10,000 | 5 / 1,398 B | 3 / 468 B | 4 / 1,324 B | 6 / 1,439 B |
| 100,000 | 6 / 1,732 B | 3 / 467 B | 5 / 1,658 B | 7 / 1,773 B |

Forward and reverse insertion produced identical roots at all three
sizes. Ordered traversal reproduced the original path sequence. Undoing
the tested replacement, insertion and deletion recovered the original
root. This experiment used ASCII paths with a common directory prefix.
It did not qualify path normalization, adversarial fanout, storage I/O,
listing cursors, or network transfer. The 100,000-entry initial inventory
contained 111,111 distinct objects. That object count makes it important
to measure a paged ordered alternative before choosing: small deltas
alone do not establish acceptable cold traversal or replica overhead.

#### Ordered pages with path-selected boundaries

A second prototype aggregated sorted entries into immutable pages. An
entry's path and the tree level select boundaries independently of its
position and payload. The experiment used a one-in-128 boundary predicate,
a minimum of two entries before a split and a maximum of 512 entries per
page. Internal pages used the first key of each child and its digest, with
the same rules at the next level. The final page may be shorter. The
prototype rebuilt sorted input to compare object reuse. It did not
implement an incremental writer.

| Entries | Initial objects / bytes | Levels | Replace first payload root | Insert near start | Delete middle entry | Rename middle entry to end |
|---:|---:|---:|---:|---:|---:|---:|
| 1,000 | 7 / 59,375 B | 2 | 2 / 7,145 B | 2 / 7,204 B | 2 / 27,854 B | 3 / 28,505 B |
| 10,000 | 66 / 594,033 B | 2 | 2 / 10,626 B | 2 / 10,685 B | 2 / 10,744 B | 3 / 14,876 B |
| 100,000 | 742 / 5,945,945 B | 3 | 3 / 24,671 B | 3 / 24,730 B | 3 / 36,766 B | 5 / 40,016 B |

At 100,000 entries this fixture had about 150 times fewer initial objects
than the compressed radix prototype, at the cost of larger individual
updates. It is the stronger candidate for compact cold traversal. A path
sequence with few eligible boundaries can still cause cascading splits
after a forced cut. Compare this against a bounded persistent ordered tree
whose split rules guarantee localized edits. A strict work bound, page byte
limit, proof of canonical reconstruction and exact receiver verification
are required before adopting either paged encoding. The table measures
object reuse on synthetic inputs, without disk, memory peak or transport
qualification.

#### Compressed radix branches with bounded leaf pages

A third prototype used the longest common path prefix of a subtree, with
ordered child labels. A subtree with at most 128 entries was stored in a
single leaf page. A larger subtree used a branch and partitioned entries
by the next byte. The encoder stored one common prefix per subtree and
suffixes in a leaf. It compared fresh builds and did not implement
incremental updates.

| Entries | Initial objects / bytes | Replace first payload root | Insert near start | Delete middle entry | Rename middle entry to end |
|---:|---:|---:|---:|---:|---:|
| 1,000 | 11 / 40,402 B | 2 / 4,357 B | 3 / 469 B | 2 / 4,317 B | 4 / 4,433 B |
| 10,000 | 111 / 404,191 B | 3 / 4,690 B | 3 / 468 B | 3 / 4,650 B | 5 / 4,766 B |
| 100,000 | 1,111 / 4,042,090 B | 4 / 5,023 B | 3 / 467 B | 4 / 4,983 B | 6 / 5,099 B |

The earlier experiment selected this layout for its disposable Rust prototype. Its page
boundaries follow path prefixes rather than ordinal rank. A leaf
overflow splits at most that leaf's prior entries and the insertion.
A branch collapse on deletion can be bounded by authenticated subtree
entry counts and a leaf byte ceiling. Rename changes at most two paths
before recomputing shared ancestors. These properties depend on canonical
prefix compression, verified counts and an explicit depth and work budget.
The synthetic fixture favors shared prefixes; test mixed directories,
long diverging paths, extreme fanout and both sides of page size
thresholds. Compare incremental roots against full reconstruction before
adding a persistent writer. The exact leaf thresholds remain open.

#### Incremental reconstruction check

A disposable Rust prototype compared the incremental tree structure
against full reconstruction after every operation. Seven operations passed
at each of 127, 128, 129, 1,000, 10,000 and 100,000 starting entries.
The cases covered insertion at the start, payload replacement, deletion,
rename by delete and insert, and insertion and removal in a different
directory. Ordered traversal matched the expected entries. Additional
cases passed with 254 outgoing labels and a shared prefix of 1,000 bytes.

This was an in-memory structural equality test with synthetic byte keys.
It did not define canonical disk bytes, exercise Unicode path policy or
measure storage, transport or memory peaks. The prototype was compiled
with warnings denied and the temporary source and binary were removed.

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

1. Which persistent encoding, bounds and internal directory representation
   should the accepted content-addressed directory tree use? Measure update
   cost and verifiable sparse exchange before fixing the writer.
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
opaque files. Ordinary repository writes still use a single model or file projection.
The experimental inventory code can encode directories, descriptors and
mixed-parent revision envelopes, copy a changed path, plan sparse
metadata and reconstruct opaque bytes from pinned native record trees.
The storage fixture receives a pack in one database transaction and
checks the entire referenced inventory before moving its head. A
truncated pack leaves staged objects and the head uncommitted. The
fixture has a separate schema and does not qualify production backup,
remote transfer or inventory publication.

Use `bimv inventory-pack inspect PACK --base BASE --head HEAD` to check
the framing, endpoints and object IDs of an experimental pack. The
command returns counts without opening a repository. The native
experimental history reader can use retained legacy parents and
externally supplied inventory envelopes in one pinned native read.

The experimental carrier uses the existing fixed-block receiver. Its
manifest binds the project and the exact base and head. A receiver can
reopen the cache, receive missing blocks and stream frames into a
disposable database with bounded reads. Successful framing and staging
do not authorize native publication. The generic archive publication
route refuses this experimental carrier.
To prepare the first pack from a saved local reference-event draft, use
`bimv inventory-pack prepare REPO OUTPUT --base BASE --identity ID --name NAME
--key KEY --transaction TX`. Supply the artifact identity commitment and
lookup key explicitly. The pack carries the descriptor, directory and revision.
The adapter declaration comes from the retained manifest and the record
tree stays in the repository. Preparation leaves the branch at its old head.

For local testing, `bimv inventory-pack verify REPO PACK --base BASE --head HEAD`
checks the native object closure. An explicit `inventory-pack transition` with
the branch name and `--confirm-transition` can publish the first inventory in a
protected reference-event draft. The inventory keeps the previous branch head
as its sole parent and must include the same model record tree when that tree
is nonempty. The artifact declaration must match the tree's retained manifest.
The transition commits the objects, receipt, branch head and profile marker
together. Use `bimv inventory inspect`, `inventory backup` and
`inventory restore` for the resulting profile. `bimv inventory list` lists
one directory at a branch head or exact revision, and `inventory artifact`
returns a selected artifact's declaration and record root. Use the same
exact revision and directory path for each page when passing `--after`.
Paths use the exact keys stored in the inventory. `bimv inventory checkout`
streams an opaque artifact to a new file, preserving its exact bytes. It
requires the compatible built-in opaque adapter and leaves existing files
in place. `bimv inventory-pack rename REPO OUTPUT --base BASE --path KEYS
--name NAME --key KEY --transaction ID` prepares a rename in the same
directory by default. Supply the display name and exact lookup key separately.
Add `--destination plans/details` to move the file into that existing
directory, or `--destination ''` to return it to the root. The destination
is a slash-separated list of exact parent keys. A missing parent or an
occupied target rejects the pack. Empty source directories remain in the
inventory. The original path stays available at the previous revision.
The pack contains the changed directories and revision. The artifact and
its records retain their IDs. The branch moves only on application.

Compare two saved inventories with `bimv inventory diff REPO --base BASE
--head HEAD`. A row shows the exact keys, file display name, identity and
descriptor before and after a change. Kinds are `added`, `removed`,
`modified`, `moved` (including a display rename) and `moved_modified`.
Only one changed occurrence per side can be paired by identity. Ambiguous
groups are reported as separate removals and additions. A replacement at
the same path with a different identity is a removal and an addition.

Rows sort by new path, or old path for removals. Repeat the two revision
IDs with `--offset` set to `next_offset` until it is null. The default
page has 50 rows, with a maximum of 256 and a 4 MiB JSON response limit.
Separate invocations recompute the bounded change set. For all remaining
pages in one pass, add `--stream`. Each line contains a complete JSON
response with the same fields as a single page. The comparison runs once
and releases the repository snapshot before writing. The sorted change
set remains in memory under the operation limits. A page may contain fewer
rows to respect the byte ceiling. An oversized single row fails. An empty
comparison emits one empty page. Consumers must require both a final null
`next_offset` and a successful exit before treating a stream as complete.
Identical subtrees are skipped.
This is a structural file comparison. It excludes empty directory changes,
directory display-only edits, payload inspection and semantic validation.

Use `bimv inventory-pack remove REPO OUTPUT --base BASE --path KEYS
--expected DESCRIPTOR --transaction ID` to prepare a revision without one
artifact. Obtain its descriptor from `inventory artifact` at BASE. A stale
descriptor, a missing path or a directory is rejected. Applying the pack
retains empty parent directories and all previous revisions. It never
deletes a file from the working directory. Use `inventory checkout` at the
earlier revision to recover an opaque file.

`bimv inventory-pack apply REPO PACK BRANCH --base BASE --head HEAD`
can advance a protected inventory branch from its exact current head. It
requires the head's first parent to be that base. Objects already present
can be reused, and an immediate retry of the same pack returns the saved
receipt.

Use `bimv inventory-pack file REPO INPUT OUTPUT --base BASE --path KEYS
--name NAME --identity ID --transaction TX` to add an opaque file in an
existing directory. Supply `--expected DESCRIPTOR` from `inventory artifact`
to replace the exact prior version while preserving its name and identity.
Apply the resulting pack explicitly. The CLI currently accepts regular
input files up to 64 MiB. Preparation reads the input file and assembles
the changed objects in memory under staging limits. Unchanged payload
objects from the previous artifact can be omitted from the pack.
To group changes in one revision, use `bimv inventory-pack batch REPO OUTPUT
--base BASE --transaction TX --message MESSAGE` and repeat `--file JSON`.
Each JSON object specifies `input` (a local file), `path` (exact inventory
keys), `name` (display name) and `identity` (artifact commitment). For an
update, include `expected` with the current descriptor ID. Each batch
accepts up to 64 files totaling at most 64 MiB. To create new parents in
the same revision, repeat `--directory` once for each missing path, for
example `--directory '{"path":"plans","name":"Plans"}'` and
`--directory '{"path":"plans/details","name":"Details"}'` for a file at
`plans/details/detail.bin`. Supply exact keys and display names separately.
The CLI accepts up to 256 new directories and 16 KiB per JSON specification.
Declaration order does not affect the pack. Existing paths, duplicates,
missing parents and declarations unused by files reject the entire batch.
Apply the completed pack once to advance the branch. To transfer an already saved change between copies, use
`bimv inventory-pack export REPO OUTPUT --base BASE --head HEAD` and apply
the pack on the destination at BASE. Both revisions must be inventory
revisions. By default BASE must be HEAD's sole parent. To send several
consecutive revisions in one pack, add `--range` to both `export` and
the destination command (`apply` or `receive`). BASE must be a strict ancestor of HEAD
through any parent. Merges include both histories with their original
parent ordering. Objects already reachable from BASE are omitted.
The receiver verifies the graph
and commits intermediate transaction receipts, objects and the destination
reference atomically. A conflicting transaction rejects the entire pack.
Historical files remain available by revision after restore.
Export verifies both full
closures from a pinned read and streams only the objects absent from BASE.
Verification cost therefore still depends on retained history.
If the destination has advanced independently, use
`bimv inventory-pack receive REPO PACK --base BASE --head HEAD` to retain
the incoming revision under `received/closure/HEAD`. The branch can be
inspected separately while the working branch retains its local changes.
The base must already exist locally. Receiving a pack does not merge it.
For large or interrupted transfers, use the [resumable inventory workflow](RESUMABLE-TRANSFER.md#multi-file-inventory-packs)
over SSH or removable media. The receiving step retains a separate branch.

### Find received work and inspect history

Use `bimv inventory branches REPO --received-only` to list received
references. Without the filter the list includes working branches.
Use `--after NAME` with the returned `next_after` to continue in name order.
Each branch page observes the current names and heads.

Run `bimv inventory log REPO --branch NAME` to read messages and ordered
parent IDs, including earlier record-based versions. The default branch
is `main`. Children precede their parents and shared ancestors appear
once. Use `--first-parent` to follow only the first parent at each merge.
Both commands return 50 rows by default and accept `--limit` from 1 to 128.

Continue a log with `--revision HEAD --after ID` using the previous
`head` and `next_after` and the same traversal mode. The ID must be in
that traversal. Each invocation checks the selected revision graph and
receipts, without inspecting file payloads. For long histories use
`--stream` for one JSON line per page from a single pinned traversal.
Graph limits still apply to the entire selected history. Transaction IDs
do not establish human authorship.

### Review and integrate retained revisions

Create a working branch at an exact local inventory revision. For example,
after reviewing a received head, use its revision ID as HEAD.

```sh
bimv inventory branch REPO review/structure --from HEAD
bimv inventory fast-forward REPO main --base BASE --head HEAD
```

These are independent operations. Creation requires an unused name.
Fast-forward requires the branch to be exactly at BASE, a strict ancestor
of HEAD through any parent. A stale base, rewind, unrelated revision or
divergent target is rejected. For divergence, prepare an explicit merge
instead. The `received/` namespace is reserved for intake. Create a
working branch to continue editing a received revision.

Both commands verify retained history, file data and receipts before
updating the reference. They create no new revision and copy no file
payloads. Verification cost depends on reachable history. The destination
reference and storage generation are checked again under the writer lock.
These local draft operations neither certify design rules nor authorize
publication. A pull can also use this path to advance to an already
retained head with zero pack bytes.

### Pull from another local copy

Run `bimv inventory pull LOCAL PEER --dry-run` to compare two accessible
repository directories. Both branches default to `main`. Use `--branch`
for the destination and `--peer-branch` for the source. The preview checks
revision metadata and receipts only. It does not certify payload integrity.

Remove `--dry-run` to import from a trusted copy. A unique maximal shared
inventory ancestor is required. The source remains read-only.

| Action | Local effect |
| --- | --- |
| `up_to_date` | Both tips match. |
| `local_ahead` | The peer tip is an ancestor. Keep the local branch. |
| `fast_forward` | Advance the selected local branch to the pinned peer tip. |
| `received` | Keep divergent work at `received/closure/HEAD` for explicit integration. |

Transfers use an anonymous temporary pack and a separate staging database.
The CLI limits a pack to 100,000 objects and 256 MiB. Temporary storage
also includes database overhead. A repeat can rebuild the same pack.
This is a one-way local draft operation without network discovery,
peer authentication or shared admission.

### Follow a trusted copy

Run `bimv inventory watch LOCAL PEER --project PROJECT --fetch-only` to
receive changes on separate branches for review. Omit `--fetch-only`
to permit fast forwards. Both modes keep divergent work separate.
The same `--fetch-only` option works for a single `inventory pull`.

The foreground process opens fresh snapshots every five seconds by default,
checks both project IDs and emits a JSON line per pass. Use
`--interval-seconds N` to change the delay or `--attempts N` to limit
the number of passes. Unchanged tips reuse the previous ancestry decision
after checking the tip receipts. An existing received reference at the
expected revision reports `already_received` without rebuilding the pack.
These checks do not replace a full integrity scan.

A busy repository or a concurrent branch update triggers a bounded retry
with increasing delay. The default failure threshold is eight consecutive
interruptions. Other errors stop the process. This command requires two
trusted, accessible local copies. It does not discover network peers,
modify the source or merge automatically.

For a remote read-only branch, use the [inventory SSH watcher](RESUMABLE-TRANSFER.md#follow-a-published-inventory-branch-over-ssh).
It always receives on separate references.

### Merge divergent copies

Use `bimv inventory-pack merge REPO OUTPUT --ours LOCAL --theirs INCOMING
--transaction TX` with two retained divergent tips. The command requires
one maximal common inventory ancestor. Independent directory changes yield
a pack with both parents in the supplied order. Apply it against LOCAL.
Repeat `--resolve '{"path":["report.bin"],"choice":"theirs"}'` once per
conflict, using the reported key components. Choose `base`, `ours` or
`theirs` for the whole entry, including its name or absence. Duplicate
and unused choices are rejected. Unresolved paths return base, local and incoming entries with
`pack_created: false`. Snapshot merges match removed keys to additions by
the stored artifact identity, even after the payload changes. A conflict
within one directory uses the original key and offers the complete renamed
entry. The lower-level directory-only API can match only exact descriptors.

For moves between directories, competing destinations, deletion
or a concurrent edit at the original path produce one conflict at the
original key. The CLI includes full key arrays in `ours_path` and
`theirs_path` for these conflicts. A missing side represents deletion.
For example, `--resolve '{"path":["source","model"],"choice":"ours"}'`
keeps the local location and descriptor while preserving unrelated edits
in all three folders. Missing parents are treated as empty during move
resolution. Choosing the base can restore just the selected file under a
deleted parent. Newly created destination folders left empty by a rejected
move are omitted. Independent files added under the same new directory
merge recursively. Occupied destinations, ambiguous moves, file versus
directory collisions and incompatible parent names can block the operation.

The check walks changed subtrees and caches verified descriptor identities
under the shared read and input byte limits. It does not load file payloads
or infer identity from names or similar contents. The merge is structural
and reports `semantically_validated: false`. Automatic
working-directory discovery and remote publication remain open.

Archive reference rows preserve external paths and metadata as records;
they do not automatically retain the referenced files. The [adapter
contract](ADAPTER-CONTRACT.md), [opaque file workflow](OPAQUE-FILES.md) and
[local web viewers](LOCAL-WEB.md) describe the implemented boundaries.
