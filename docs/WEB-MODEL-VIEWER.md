<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Web model viewer

Status: **scene source API version 1 and a clearly marked Model view shell are
implemented; web transport, rendered viewport, and format providers are not**.
The local web view does not currently render model geometry. The branch diff
also has a visual record-count summary, with hashes tucked into technical
details. This does not claim semantic BIM comparison or a working 3D viewer.

The portable [`adapter::scene` Rust API](../crates/gitb-core/src/adapter/scene.rs)
binds scene metadata to an exact project and revision, checks declared bounds,
and validates streamed triangle meshes under cumulative object, geometry,
byte, output, and work limits. Geometry coverage is explicitly scoped, and a
scene identifier is not treated as a verified content hash. The default
100,000-object limit applies to one generated/displayed scene, not the complete
model's record count; a partial view must say which view or region it covers.
The API is not a browser wire format, does not persist scene data, and does not
provide a geometry generator.

## User-facing result

The optional browser view should let a designer inspect a selected model
revision, compare two exact revisions visually, and select an element to read
its adapter-provided description. Added, removed and modified elements should
be visibly distinct. A side-by-side or overlay comparison must identify both
source revisions and keep unchanged geometry unobtrusive.

Raw addresses and content hashes remain available as technical details, but
they are not the primary explanation of a model change. When an adapter cannot
establish that two records refer to the same element, the viewer must show the
two states separately or mark the correspondence as unknown. It must not
present a changed numeric address as a confirmed element modification.

## Adapter boundary

The viewer consumes a derived, read-only scene for one exact model revision.
The format adapter or its host supplies:

- a scene identity bound to the exact project, revision, adapter declaration,
  and scene-generator version;
- bounded geometry chunks, coordinate system, units, bounds, and display
  materials;
- per-object adapter identity when available, plus a bounded human-readable
  label and optional property summary;
- an explicit identity-coverage result so the UI can distinguish permanent
  correspondence, lineage-limited correspondence, and no object identity.

The generic core does not parse application payloads or infer geometry from
record keys. The scene is a regenerable presentation product, not model source
data, a second project copy, a merge input, or semantic-validation evidence.
Geometry and labels must be derived from the exact selected revision; the
viewer must never silently show a live working model while labeling it with an
older revision ID.

An adapter may use a host's valid geometry cache as an acceleration hint only
after the host verifies that cache against the exact document and renderer
version. A cache alone is not authoritative geometry. If the host cannot
provide a valid scene, the viewer reports that geometry is unavailable rather
than approximating it from opaque records.

## Revision comparison

The viewer requests each endpoint scene using its exact revision and adapter
declaration. It may color an object as added, removed, or modified only when
the adapter declares a comparable identity scheme for both endpoints and the
scene response is complete for the displayed scope. Otherwise it labels the
comparison as incomplete or unaligned and exposes the two endpoint scenes
without implying semantic correspondence.

Rendering status is separate from merge status. A visually clean overlay does
not establish dependency consistency, geometric validity, or design-rule
validity. A record conflict can be highlighted, but the viewer does not
resolve or publish it.

## Resource and security requirements

Scene generation and delivery must use explicit limits for object count,
vertices, indices, bytes, decoded memory, work, and wall time. It must support
cancellation, bounded chunk streaming, and useful failure when a limit is
reached; it must not allocate an entire unbounded scene before checking its
size. Large-model work should use spatial bounds and level-of-detail or
equivalent techniques, with performance measured on representative models
before making capacity claims.

The local web service remains loopback-only unless a separate authenticated
network design is approved. Geometry and labels are untrusted presentation
data: the browser inserts text as text, validates numeric ranges, and makes no
external resource requests. Scene endpoints remain read-only and use the same
exact revision guards as other repository reads.

## Delivery order

1. Define a bounded browser transport over the portable scene API, independently
   from persisted workflow bytes.
2. Add a test scene provider and a browser viewport with camera controls,
   element selection, revision labels, and explicit unavailable/partial states.
3. Implement a BIMopen host provider using host-owned geometry generation,
   stable element GUIDs, and the host's generated reference/identity schema.
   GitB must not invent these values or make its current evolving file layout a
   permanent viewer contract.
4. Add exact-revision, stale-scene, missing-identity, malformed-geometry,
   cancellation, size-limit, and comparison-coverage tests.
5. Measure rendering and scene-generation time and peak memory on representative
   models, including large object counts, before claiming scale support.

The BIMopen provider and any shared cross-format viewer format still require
host coordination. Supporting one scene representation does not establish
cross-application semantic equivalence.
