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

The core must retain exact artifact bytes and stable project-relative names,
while format adapters own parsing, identity, semantic description, validation
and viewer capabilities. A format viewer receives an immutable artifact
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

This likely requires a versioned multi-artifact revision envelope and
composition rules; the current adapter declaration binds one projection, and
the current opaque workflow versions one whole file per branch. Do not treat
the proposed model as implemented or change a persisted format until its
migration and compatibility plan is reviewed. In particular, determine how
artifact-specific ancestry, independent edits and merge bases fit the shared
project DAG.

An artifact adapter should declare at least its stable format identifier and
version, content and identity guarantees, safe display metadata, available
viewer/comparison capabilities, applicable resource bounds, and the versions
of its persistent projection readers. Names and media types supplied by an
adapter are descriptive; they must not be used as proof of content validity.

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

The core opaque adapter can version, compare and restore exact bytes for one
file. It does not retain that file's source path as a browsable project tree,
list multiple files in a project revision or compose a file tree with a
structured model adapter. The local WebUI can display a standalone opaque
README, license, or text file at an exact saved revision. The bounded CommonMark preview
formats Markdown and keeps a literal source view. The local WebUI's
**Linked files** area is only populated when a format adapter exposes such
data; no generic project-file listing is available yet. The [adapter
contract](ADAPTER-CONTRACT.md), [opaque file workflow](OPAQUE-FILES.md) and
[viewer design](WEB-MODEL-VIEWER.md) describe the existing boundaries.
