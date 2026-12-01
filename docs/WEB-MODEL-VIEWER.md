<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Web model viewer

Status: **scene source API version 1, bounded wire encoding and verification,
chunked HTTP delivery, explicit local scene attachments, and a WebGL 2
viewport are implemented**. A host can generate a scene outside the service
and supply it via `gitb web --scene-file`. Automatic geometry generation
through the BIMopen plugin remains open. The branch diff has a visual record-count summary, with hashes tucked into
technical details. This does not claim semantic BIM comparison or qualified
large-model rendering.

The portable [`adapter::scene` Rust API](../crates/gitb-core/src/adapter/scene.rs)
binds scene metadata to an exact project and revision, checks declared bounds,
and validates streamed triangle meshes under cumulative object, geometry,
byte, output, and work limits. Geometry coverage is explicitly scoped, and a
scene identifier is not treated as a verified content hash. The default
100,000-object limit applies to one generated/displayed scene, not the complete
model's record count; a partial view must say which view or region it covers.
The API does not persist scene data or provide a geometry generator.

## Binary scene wire format version 1

`adapter::scene::wire::write_scene` writes frames directly to a caller-owned
writer as the provider emits each object. It does not collect the complete
encoded scene in memory. The stream begins with `GBSC` and a big-endian `u16`
wire version. Each following frame has a one-byte kind and a big-endian `u32`
payload length:

- **Descriptor (kind 1):** bounded JSON descriptor, at most 64 KiB.
- **Object (kind 2):** four big-endian `u32` lengths/counts (key bytes, UTF-8
  label bytes, vertex count, index count), four RGBA bytes, key, label,
  XYZ `f32` coordinates in little-endian order, then `u32` triangle indices
  in little-endian order.
- **Complete (kind 3):** exactly four big-endian `u64` counters: objects,
  vertices, indices, and logical scene bytes.

The complete frame is emitted only after the provider and checked scene sink
finish successfully. A receiver must reject a stream with no final complete
frame or mismatched counters. Output accounting includes the header, descriptor,
frame overhead and footer; the configured scene byte limit applies to the
entire wire stream. A fixed 64 KiB scratch buffer encodes numeric geometry.
Provider and writer errors stop the stream immediately. The local HTTP endpoint
`/api/scene?revision=<content-id>` streams this format using HTTP chunked
transfer and a fixed 64 KiB output buffer. It binds the request to the selected
project and exact retained revision. The terminal HTTP chunk is sent only after
the provider emits a valid complete frame; errors leave an incomplete response
that the browser rejects. The local web command also accepts explicitly
supplied scene files. At startup it verifies the complete wire data, exact
project, retained revision and retained adapter declaration, then holds the
verified bytes for the session. It serves each attachment only for its
declared revision. Without a scene for the requested revision, the endpoint
returns `503` with a readable explanation.

The browser incrementally reads frames, checks the exact project/revision,
descriptor bounds, per-object geometry, cumulative object/vertex/index/byte
limits and completion counters, then displays the complete scene in a WebGL 2
viewport. Middle drag pans the model, while right drag or Shift with middle
drag orbits it. Primary drag also orbits unless the Pan tool is active. The
wheel zooms around the cursor. The orientation cube follows the camera and
its faces choose one of six orthographic directions. Home resets rotation,
zoom and pan. Click a visible surface or use label search to select an
element. The selection blends cyan over the nearest visible surface and adds
a bright outline. Clicking empty space clears it. GPU
buffers are not drawn until the complete marker and end of stream are verified;
incomplete scenes are discarded. The selected revision and declared units,
coordinate system, identity coverage and geometry coverage remain visible.
The browser currently renders coordinates as supplied by the provider; the
provider must emit geometry in the viewer's declared coordinate convention.

## User-facing result

The project home lets the user choose a branch and open its model in a
dedicated viewer bound to the exact selected revision. The file list and
history are separate views. The viewer should let a designer
inspect the model, compare two exact revisions visually, and select an element
to read its adapter-provided description. Added, removed and modified elements
should be visibly distinct. A side-by-side or overlay comparison must identify
both source revisions and keep unchanged geometry unobtrusive. Until an adapter
provides geometry or linked-file metadata, the interface reports their absence
instead of inferring them from stored record addresses.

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

Visual revision comparison is the next user-facing viewer priority. It uses
one camera and a selectable list of changes. Clicking a change focuses its
element in the scene. The list and legend identify the change in text as well
as by color:

| Change | Geometry | Appearance |
|---|---|---|
| Added | New revision | Green |
| Modified | New revision, with the old state available for inspection | Yellow |
| Removed | Old revision | Red |
| Unchanged | Shared comparison scope | Translucent gray |

Both scenes stay bound to the exact selected revisions and the adapter
declaration. For BIMopen, the host supplies permanent element GUIDs and
the evidence used to classify a modification, including changes to model
properties that leave the rendered mesh unchanged. GitB does not derive
identity from local IDs, mesh order, geometry, or the choice of level of detail.
Absence can establish an addition or removal only in a common scope with
verified identities and complete comparison coverage. A filtered view or a
block still loading cannot establish absence. The viewer can show the two
states separately when correspondence is unknown. The existing Casa scenes
carry representation-only IDs and therefore remain individual previews.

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

## Next delivery steps

1. Define the handoff for a headless BIMopen run that generates meshes from
   an exact retained model revision and supplies GUIDs, coordinate metadata,
   coverage and bounds. GitB consumes it as a presentation artifact. BIMopen
   retains responsibility for generating geometry. Wire attachment already
   supports individual previews; production headless export and the plugin
   handoff require coordination with the host.
2. Connect the visual comparison and change list to exact endpoint scenes.
   Verify stale revisions, mismatched coordinates, missing GUIDs, incomplete
   coverage, property-only changes, removals and list-to-scene focus.
3. Bound geometry by spatial blocks and levels of detail. Load a coarse view
   first, then refine what is visible or selected. Keep element GUIDs stable
   across levels and make missing or pending coverage explicit. The current
   validated full-scene transport does not yet support this progressive view.
4. Measure representative villa and condominium projects using fixed,
   recorded revision pairs. Record geometry generation time, time to first
   usable view, time to selected detail, transfer size, peak browser and
   host memory, and pan/orbit and selection latency. Include cold and warm
   runs and state the model sizes, hardware, browser and coverage. Publish
   the measurements before making capacity claims.

The BIMopen provider and any shared cross-format viewer format still require
host coordination. Supporting one scene representation does not establish
cross-application semantic equivalence.

The broader direction for viewing non-model deliverables, including drawings,
reports, images, quantity takeoffs and project documentation, is recorded in
[project artifacts and format viewers](PROJECT-ARTIFACTS.md). The current scene
API covers model geometry only; it is not yet a multi-file project browser or
a general document-viewer contract.
