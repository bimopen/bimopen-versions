<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Web model viewer

The WebGL 2 viewer supports the orientation cube, pan, orbit and cursor
zoom, element search grouped by category, a properties panel, and a section
box with six movable faces and filled cuts. Geometry and element descriptions
come from the format host. The local service can open an archived scene for
an exact retained revision, even when the host is unavailable. Selected
archived scenes can travel as [resumable SSH artifacts](RESUMABLE-TRANSFER.md#send-the-scenes-selected-for-retained-revisions).
The production BIMopen plugin handoff, automatic paired scene and history
delivery, and large-model qualification remain open.

The portable [`adapter::scene` Rust API](../crates/bimv-core/src/adapter/scene.rs)
binds scene metadata to an exact project and revision, checks declared bounds,
and validates streamed triangle meshes under cumulative object, geometry,
byte, output, and work limits. Geometry coverage is explicitly scoped, and a
scene identifier is not treated as a verified content hash. The default
100,000-object limit applies to one generated/displayed scene, not the complete
model's record count; a partial view must say which view or region it covers.
The API does not persist scene data or provide a geometry generator.

## Binary scene wire format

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

Version 1 uses only these three frame kinds and remains readable. Version 2
keeps the descriptor's source protocol version at 1 and adds these bounded
JSON frames:

- **Coverage details (kind 4):** immediately after the descriptor. An
  incomplete scene lists the omitted views, regions, or element categories.
- **Element details (kind 5):** immediately before each object. Supplies
  category, name, optional type, up to 32 name/value properties, and optional
  material name, roughness, and metallic values. The object supplies its
  adapter-issued key, label and base RGBA color. The viewer currently uses
  that base color for shading.

Each presentation payload is limited to 16 KiB, with up to 16 MiB across the
scene. The writer emits v2 via `write_scene_with_presentation` by default.
All three versions use the same completion counters and mesh limits.

Version 3 adds a required `element_key` to each element details frame.
It is a canonical lowercase hex string of 1 to 128 bytes before encoding.
Several meshes can share this element key. The binary object key remains
unique per mesh. The viewer lists and selects each element once, even when
its meshes are interleaved in the stream. Comparisons match the element key
and ignore mesh ordinals and mesh order within the element.
The writer and reader reject element keys in version 2 frames.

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
verified bytes for the session. With `--save-scenes`, it instead archives
checksummed files under the repository's `scenes` directory, addressed by
revision. Retrying an identical attachment is safe. A different payload
for the same revision is rejected. Subsequent sessions load only the
requested archived scene, verify its checksum and recheck the project,
revision and adapter declaration before serving it. Copy the `scenes`
directory alongside the repository to keep these renderings. The
[local scene commands](LOCAL-WEB.md) can also check, attach and export one
verified GBSC for an exact retained revision. The exported bytes can travel
separately and be attached on another replica of the same model history.
[Backups with scenes](LOCAL-WEB.md#back-up-a-project-with-archived-scenes)
carry this archive with canonical history. The directory uses
`history.bimv`, `scenes/`, and `scene-index.json`. The version-1 index
binds the project and snapshot to a scene count, byte count and SHA-256
commitment. The commitment hashes the ASCII domain string `bimv-scene-set-v1`
followed by each entry in ascending revision and level order. Each entry
contains the 32-byte revision, one level byte (0 for detail and 1 for preview),
the raw GBSC length as a big-endian unsigned 64-bit integer and its 32-byte
SHA-256 digest. The index's byte count includes the 32-byte wrapper on every
archived file. The result reports the digest of the complete index file so
that callers can pin it independently.

A backup with spatial sets uses index version 2. Its additional
`spatial` commitment hashes the ASCII domain string
`bimv-spatial-scene-backup-v1` followed by each 32-byte revision and
32-byte SHA-256 digest of its complete tile index in ascending revision
order. Each tile index binds the raw GBSC files by digest and length.
Restore verifies all referenced files before publishing the repository.
Version-1 backups remain readable.

Plain backup files and incremental exchange carry the model history. A
[scene selection package](RESUMABLE-TRANSFER.md#send-the-scenes-selected-for-retained-revisions)
can accompany a delta. It reuses the scene set commitment with a version-1
`scene-set.json` index that lists the retained revisions instead of a full
backup snapshot. The local web endpoint reports a missing scene with `503`. Automatic regeneration
requires a handoff to the format host for the exact revision.

The browser incrementally reads frames, checks the exact project/revision,
descriptor bounds, per-object geometry, cumulative object/vertex/index/byte
limits and completion counters, then displays the complete scene in a WebGL 2
viewport. The viewer opens the graphics context after receiving the descriptor
for the selected revision. A comparison also checks that the two descriptors
are compatible before initializing its renderer. Middle drag pans the model, while right drag or Shift with middle
drag orbits it. Primary drag also orbits unless the Pan tool is active. The
wheel zooms around the cursor. Camera and section updates retain every input
delta and schedule at most one viewport redraw per animation frame.
A Chrome WebGL 2 component check exercised bursts of 30 pointer events
and 20 wheel events, then hid and reopened a retained scene with a section
update pending. The orientation cube follows the camera and
its faces choose one of six orthographic directions. Home resets rotation,
zoom and pan. Click a visible surface or use the category search to select an
element and inspect its adapter-supplied properties. The search covers all
loaded elements and matches canonically equivalent Unicode spellings.
Labels retain the adapter spelling and derive text direction from their
contents. The list shows up to 64 categories per page and up to
30 elements per opened category page. Categories that start closed
build their element controls when first opened. A Chrome component
check exercised search, paging and selection on a synthetic 100,000-element
list without loading geometry. The selection blends cyan
over the nearest visible surface and adds a bright outline. Clicking empty space
clears it. The Section box button toggles clipping, and each of the six face
handles can be dragged or moved with the arrow keys. The box is a local view
control. Closed meshes with consistent winding produce hatched fills through
WebGL stencil counting. Open or inconsistent meshes can produce incomplete or
incorrect fills. GPUs without a stencil buffer still support clipping. The
cut also limits which mesh faces can be picked. GPU
buffers are not drawn until the complete marker and end of stream are verified.
Small meshes share upload batches of up to 8,192 vertices or 24,576 indices.
A larger mesh uses its decoded arrays directly. Fixed upload scratch uses
224 KiB for the current model and up to 192 KiB for previous shapes in a
comparison. This is separate from decoded scene memory and GPU buffers.
See the [upload measurements](BENCHMARKS.md#webgl-scene-uploads-2026-12-03). The selected revision and declared units,
coordinate system, identity coverage and geometry coverage remain visible.
The browser uses a right-handed coordinate system with Y up. Adapters
convert positions and winding to that convention before writing a scene.

## Coarse preview and detail

A format host may supply two GBSC scenes for the same retained revision.
The detail scene stays at the existing archive address. The optional preview
is stored separately and has its own cap of 2 MiB and 10,000 objects.
Both scenes pass the same exact project, revision, adapter and wire
validation. The host generates both meshes and preserves the stable element
keys it represents. A preview with omissions describes them as partial
coverage.

`GET /api/scene?revision=<content-id>&level=auto` returns the verified preview
when available and otherwise returns detail. The response identifies the
chosen level in `X-Bimv-Scene-Level`. A corrupt optional preview also falls
back to detail. Explicit `level=preview` reports a corrupt or unavailable
preview. `level=comparison` requests detail and skips preview. In either
automatic or comparison mode, if no applicable scene is saved and no live
producer is configured, the response can return the saved spatial index
with level `spatial`. When opening a single revision this way, the viewer
selects the region nearest the model center and enables camera following.
Requests without a level continue to return detail.

For a single revision, the viewer displays the verified preview and starts
loading detail. A matching detail scene replaces it after independent full
verification. The two descriptors must agree on adapter declaration,
coordinate system, units, view scope and bounds. Camera orientation, zoom,
pan and section are preserved. The selected element is preserved when a
unique permanent key appears at both levels. If detail is unavailable or
incompatible, the preview stays usable with an explanation. Visual comparison
continues to use detail scenes for both revisions.

## User-facing result

The project home lets the user choose a branch and open its model in a
dedicated viewer bound to the exact selected revision. The file list and
history are separate views. Leaving the viewer can retain one verified detail
scene for immediate reopening at the same project and revision. The retained
view includes its camera, section and selected element. Retention allows up
to 4 MiB of scene wire data, 4,096 elements and 16 MiB of estimated model,
picking and outline buffer allocations. Browser and driver overhead are
outside these logical limits. Revision changes and graphics context loss
release the retained view. The Compare tab opens two branch heads in the same
3D viewport. Branch history can open a revision against its single parent. Record details remain
available from either entry point, including when a scene is unavailable.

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

When a full scene is unavailable, the comparison can use saved spatial
blocks. The region selector lists blocks from the base revision, or from the
target if only the target uses blocks. It starts with the region nearest
that revision's center. When both revisions use blocks, the target opens
up to eight blocks intersecting the selected base bounds, prioritized by
distance from the selected center. The viewer reports overlapping blocks
left out by this limit. If there is no overlap, it uses the nearest target
block. Both sides share the browser's scene
budget. Matching elements can show changes and previous geometry.
When a selected change has previous geometry, the properties panel can
center the camera on either version without changing the selection,
zoom, orientation or section box. Use the previous geometry control in
the changes panel to show all previous meshes, only the selected element
or hide the overlay. The setting affects both the fill and dashed outline.
When either scene is partial, grouped elements with unmatched parts are
marked as coverage unknown unless a mesh present in both scenes shows a
confirmed change. The previous overlay draws only the matched parts whose
geometry is different in this case.
Elements present on just one side have unknown coverage. A change that
moves an element outside the loaded blocks can therefore remain unclassified.

With `0cf668e`, a Chrome WebGL2 check compared the full base Casa scene
with two saved target blocks. The sofa was visible as a modified element.
Filtering for it, switching to the other region, then switching back kept
the query and restored the matching row. This run exercised a full base
and a block-backed target.

The 3D comparison uses one camera, a legend, and a searchable, paged list
of changed elements. Selecting a change centers its mesh and opens its
properties. Where both versions supply properties, the viewer lists the
changed values side by side and retains the full base properties.
Repeated property names are paired in adapter order.
The base and target models also open individually. The legend and list
identify changes in text as well as color:

| Change | Geometry | Appearance |
|---|---|---|
| Added | New revision | Green |
| Modified | Target revision, plus the base mesh when geometry differs | Solid yellow target and translucent yellow base with a dashed outline |
| Removed | Old revision | Red |
| Unchanged | Shared comparison scope | Translucent gray |

The comparison requires permanent adapter-issued keys and matching adapter
declaration, view scope, coordinate system, units, wire version, and generator
identity and version. Two branches pointing to the same revision share a single
scene load and display its visible geometry as unchanged. It compares mesh positions, indices, color, label, and supplied
presentation properties. Producers should emit deterministic meshes and
presentation data for the same element. A change to tessellation or a
rendered dependency can appear as modified, as can an exported property
change with identical geometry. Changes outside the exported data are outside
the scope of this comparison.

An unmatched element counts as added or removed only when both scene
descriptors report complete geometry for the shared scope. The adapter uses
a scope identifier that distinguishes coverage boundaries and visibility
settings that would otherwise change which elements can appear. When either
scene is partial, unmatched elements remain gray with correspondence marked
unknown. The comparison identifies the omissions separately for the
base and target revisions. Each draw uses the closest translucent context surface so it does
not mask changed solids. The previous mesh fill stays behind the solid changes,
and its dashed silhouette remains visible where the two positions overlap.
Both meshes follow the same camera and section box. Picking and the change list
use the target mesh for modified elements. Property-only changes keep a single
mesh. Both revisions share the ordinary browser scene budget while loading.
Only base meshes with changed geometry reach the GPU as an extra overlay.
Grouped comparisons retain decoded meshes from both revisions within the
shared input budget. The browser releases each element's decoded meshes
once it has queued the result for rendering. Between elements it yields
when a processing slice expires, so leaving the view can cancel the
remaining comparison. One element with many parts can still take longer
than a slice. Spatial streaming remains necessary to reduce the initial
working set for large models.
Multi-format identity
mapping, large-model qualification, and progressive streaming remain open.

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

## Manual scene export from the BIMopen editor

The BIMopen command-plugin interface can query the open document and offer
an output file through the host's save dialog. The `elements` query includes
both numeric IDs and host UIDs. The `parts` query supplies host-generated
triangles in model metres, grouped by numeric element ID and annotated with
category, material and color. The plugin can join the two answers within
one command invocation. The BIMopen adapter's
`scene_input::HostSceneInput` reads these JSON responses, checks the
element mapping and geometry limits, and keeps each host material part
available for the scene encoder. Query arrays can also be decoded with
`HostSceneInput::from_plugin_readers`, using one shared byte allowance
and validating rows as they are read. This avoids collecting complete
JSON bodies in the adapter when the producer supplies streams. The
validated geometry remains available for partitioning.
`HostSceneInput::write_wire_scene` writes version 3 frames for the
caller-supplied revision and view scope. The encoder converts BIMopen's
right-handed Z-up coordinates to right-handed Y-up for the viewer. All
parts of an element share its scene identity. The current query UID is
derived from the project UID and local element number. It identifies an
element inside the scene and cannot distinguish independent births in
disconnected copies. Query output alone supports representation-only
identity. A producer can supply a complete permanent host mapping from
the same document state via `HostSceneInput::with_permanent_element_ids`.
The encoder checks completeness and uniqueness within the result. Stable
identity across revisions remains the host's responsibility. Earlier
Casa comparisons used the UID of an existing edited element as fixture
evidence for the overlay only. Selection
and 3D view scope must be recorded explicitly. If a
part cannot be mapped to an element, the provider must describe incomplete
coverage or reject the export.

This interface reads the currently open document and materializes the
query result as JSON. It has no revision or tile parameter. A manual
export can serve a small-model demonstration. Binding a scene to a retained
revision requires the native host to establish that the exact document
state was saved. Large-model qualification requires bounded host geometry
queries and a streaming handoff.

### Regional export from the checked host input

`HostSceneInput::write_wire_region` emits the full meshes of elements
whose aggregate bounds intersect a closed box in BIMopen model metres.
A crossing element keeps all of its material parts and the same mesh and
element keys in overlapping exports. Each result is partial and carries
a coverage explanation. Its wire bounds enclose the emitted meshes, which
can extend past the request box.

The encoder reuses element bounds collected during query validation. It
still receives the full host query result. A regional export is
independently readable as a v3 scene.

A producer that needs a whole-model block set can call
`HostSceneInput::write_wire_tiles`. It partitions element centers along
the widest axis and keeps each element, including all material parts,
in exactly one block. The actual geometry bounds can overlap while
each mesh is emitted only once. The writer emits one v3 block at a time
and enforces scene byte and mesh limits. It refuses an element that
cannot fit into a single block without splitting. The caller publishes
the set only after all blocks were emitted successfully.

Archive a set of regional exports in one operation:

```sh
bimv scene attach-tiles ./project.bimv "$REVISION" --tile west.gbsc --tile east.gbsc
```

All tiles must be nonempty v3 scenes with partial coverage and the same
project, retained revision, adapter declaration, view scope, coordinate
system, units, identity coverage and generator. Each tile is limited to
2 MiB and 10,000 mesh records. A set is limited to 1,024 tiles, 512 MiB of
wire data and 120 seconds of cooperative processing. An immutable set
is published as a directory with a digest-addressed tile file for each
member and a versioned `tiles.json` index containing each tile's bounds,
mesh count and byte length. A rejected initial input leaves the revision
with no published set. Exact retries verify the existing set. An editor
host can also [attach a set through its private inbox](EDITOR-STDIO.md#attach-a-host-generated-spatial-scene)
while the service owns the repository.

Spatial sets live under `scenes/spatial`. The legacy local `scene-tiles`
layout remains readable. The
read-only loopback API serves the bounded JSON index at
`GET /api/scene-tiles?revision=<revision>`. Add `&tile=<digest>` to
retrieve one member as a GBSC file. Both requests require the existing
viewer session token. The service checks that the tile is indexed, checks
the digest, verifies the retained adapter declaration, and compares the
stream bounds and mesh count with the index. Missing sets or members
return 404. In a single-revision view, **Browse regions** lists the
available regions by their bounds. Selecting one loads only that block,
cancels any superseded scene request and fits the camera to the block.
Switching back to **Whole model** uses the existing scene path. The
optional **Include adjacent regions** control loads up to eight
blocks whose geometry bounds intersect the selected block. The browser
fits their combined bounds and uploads shared mesh keys once. A repeated
key with different geometry or presentation invalidates the combined view.
**Follow camera** frames the indexed scene and requests up to eight blocks
whose projected bounds overlap the viewport, with priority near the screen
center. The section box excludes blocks entirely outside its bounds. The
previous view stays interactive while replacement geometry is verified.
Later swaps preserve camera and section state. The browser rebuilds the
displayed batch using a cache of fully verified blocks from the selected
revision. The cache keeps up to 16 blocks and 16 MiB of equivalent wire
data, evicting least recently used blocks first. Both network and cached
data count toward the same scene budget. Backups created with
`--include-scenes` include spatial sets and restore them with the history.
The backup index binds the verified tile indexes and through them each
block's digest. Directory packages made with `scene pack` include spatial
sets for the selected revisions and use index version 2 when needed.
`scene unpack` verifies and installs those sets for retained revisions,
with exact retries reusing identical installed sets. The resumable
scene carrier carries both package versions. A host can opt into
version 2 through the negotiated
[editor scene exchange](EDITOR-STDIO.md#optional-spatial-scene-exchange).
Add `--without-spatial` to `scene pack` to produce a version-1 package
explicitly.

A two-region Casa run verified that Chrome can open either region
without an archived full-detail scene. Each selection made one geometry
request. The full export and the two regions were also compared by mesh
key. [Transfer sizes and overlap](BENCHMARKS.md#spatial-region-transfers-on-casa-2026-12-24)

### Executed scene handoff check

A separate Linux host query on the distribution sample `garden.bpr`
returned 327 element entries and 302 mesh parts. The debug probe used
built-in host components without runtime geometry plugins. It took 1.92 s
and peaked at 279,896 KiB RSS, including reading and loading the native
container and writing both query outputs. The source checksum matched
before and after. These measurements cover host scene extraction only.

A separate end-to-end check imported the unchanged Garden sample using
the native 2027 archive command. The CLI attached a 373,633-byte neutral
scene from the host query capture and reported it available for the
exact archived revision. Headless Chrome opened that revision in WebGL 2
and displayed the partial-coverage notice. The capture declares
representation-only element identity.


A local Linux qualification invoked BIMopen's command query implementation
on the archived inputs for two building samples. It used the built-in host
components available to the qualification process and declared partial
coverage because it did not load runtime geometry plugins. An independent
database comparison matched every native table and record against each
retained archive before encoding the scene for its exact revision. The
neutral wire reader then verified the descriptor, mesh counts and stream.

| Sample | Mesh parts | Triangles | Scene bytes |
| --- | ---: | ---: | ---: |
| `casa.bpr` | 339 | 12,956 | 738,833 |
| `villa-aurora.bpr` | 573 | 19,552 | 1,137,925 |

Chrome WebGL2 displayed both archived revision scenes from a two-repository
local workspace. The check recomputed the Y-up bounds independently from the
host JSON. The ViewCube switched to the top view, the pan control toggled,
and a section box face moved using the keyboard. Selecting an element
displayed its material and UID, and both scenes displayed the declared
coverage omission. The re-encoded scenes occupied 738,837 and 1,137,929
bytes respectively.

### Executed comparison across native revisions

A second qualification copied `casa.bpr`, moved the living-room sofa in
BIMopen and reopened the saved copy before exporting its geometry. Only
the four material parts of that element changed in the host export.
Both copies were archived as consecutive revisions. The original branch
was kept at the base revision, and each v3 scene was verified and
attached to its own revision.

Chrome WebGL2 reported one modified element and 58 unchanged elements.
The change list showed a single sofa entry, which could be selected,
and the legend included the previous geometry overlay. Both scenes
retained partial coverage because the qualification host did not load
runtime geometry plugins. Runtime plugin export, visual additions and
removals with complete host coverage, and large-model latency remain
separate qualification tasks.

With the navigation change in `56751a4`, the same retained pair was
opened from the latest revision's **Compare with previous revision in
3D** action in Chrome. The WebGL2 scene showed one modified sofa and
58 unchanged elements. Selecting the sofa displayed its details, and
returning to history preserved the expanded revision. This run exercised
the single-parent history action on real retained scenes; the multi-parent
chooser was verified separately with simulated responses.

### Distribution samples with command-capture identities

A Linux probe loaded the distributed Garden and Villa Aurora models through
BIMopen and translated one element by 0.5 m along both horizontal axes.
It saved each changed model to a separate file and reopened the saved state.
The host command query returned exactly one changed geometry group in each
pair, matching the translated element. Both originals retained their
checksums.

| Sample | Translated local element | Mesh parts per revision | Archived scene bytes per revision |
| --- | ---: | ---: | ---: |
| Garden | 274 | 302 | 373,601 |
| Villa Aurora | 332 | 573 | 1,166,610 |

Each original and edited copy was archived as consecutive native revisions.
The command-capture attachment accepted all four scenes. Chrome opened each
pair from revision history and displayed the permanent-identity requirement
before drawing a comparison. The target model opened separately in WebGL 2
with the capture coverage notice. The probe used built-in host geometry
and the version-1 command capture envelope. This verifies the comparison
guard and fallback with real model pairs. Color classification and the
previous geometry overlay for these samples still require permanent keys
from the host.

## Manual export from the BIMopen command plugin

The optional source in `integrations/bimopen-scene-export` targets the
BIMopen command plugin API 0.4. Set `BIMOPEN_PLUGIN_WIT` to the host's WIT
directory and build the component:

```sh
cargo build --locked --release --target wasm32-wasip2 \
  --manifest-path integrations/bimopen-scene-export/Cargo.toml
```

A locked, offline release build against the WIT from BIMopen revision
`145c4d540` produced a 75,040-byte WebAssembly component with a component
header. This qualifies compilation against that host interface. The
headless smoke check below covers loading, invocation and attachment.
Invoking the command through the desktop save dialog remains to be verified.

In BIMopen's plugin directory, create a `bimopen-versions-scene-export`
subdirectory. Copy `plugin.json` into it, then copy the built
`bimopen_versions_scene_export.wasm` as `bimopen-versions-scene-export.wasm`.
The host looks for a component filename matching the manifest ID.
**Export Versions scene input** reads
`elements` and `parts` in one command invocation and offers a
`.bimvquery` file through the host's save interface. It does not open a
Versions repository or write the BIMopen model.

The capture is bounded to 32 MiB after the host returns the query data.
Version 2 of the capture envelope starts with the eight-byte marker
`BIMVQ\0\x02\0`, two unsigned big-endian 64-bit lengths for the query
arrays, an unsigned big-endian 16-bit view-name length, and that many
UTF-8 bytes. The original element and part JSON arrays follow. Version 1
(`BIMVQ\0\x01\0`) has the same array lengths followed directly by the
arrays. It requires an explicit `--view-scope` at attachment.

`HostSceneInput::from_plugin_capture` decodes the arrays in sequence.
The CLI hashes the bytes during that same read. The query identities
are representation-only unless the host supplies a permanent mapping.
The capture does not bind to a committed revision or certify complete
geometry. The export dialog offers the default 3D scope and the named
3D views exposed by BIMopen. For a named view, the plugin passes its
ID to the host geometry query and suggests
`model-view-<id>.bimvquery`. The host query applies the saved view's
visibility rules and may omit parts outside its section box. It does
not clip triangles against the section faces.

Select the matching retained BIMopen revision. The CLI uses the
scope recorded by the producer. If supplied, `--view-scope` must match
the recorded scope:

```sh
bimv scene attach-bimopen-capture project.bimv "$REVISION" model.bimvquery
```

The command verifies the retained adapter declaration, encodes the geometry
and attaches a partial scene for the exact revision. It retains an existing
identical attachment and refuses to replace different archived bytes for the
same revision. Open that revision in the local web viewer to inspect it.
The producer remains responsible for ensuring the capture and revision
describe the same document state.

Add `--spatial` to partition the capture and publish a verified block set.
An optional `--max-meshes-per-block` lowers the default limit of 10,000
parts. The existing 2 MiB per-block limit applies, and the parts of an
element stay together. The command stages within the repository, verifies
the entire set and supports an identical retry. With no archived detail
or preview, the viewer opens a region and follows the camera. The capture
input is still bounded to 32 MiB.

### Headless plugin smoke check

On Linux, the BIMopen command loader instantiated the packaged WebAssembly
component and invoked the export against live query results from two native
2027 models. The host registered its built-in kinds and opened each file
in memory. The command returned one save-file effect containing the exact
element and geometry query arrays. A failing query returned an error and
produced no file effect.

| Model | Capture bytes | Archived scene payload bytes | Mesh parts |
| --- | ---: | ---: | ---: |
| Casa | 1,203,623 | 750,320 | 339 |
| Villa Aurora | 1,827,552 | 1,170,074 | 573 |

The CLI imported each model archive, attached the capture to its exact
revision, accepted an identical retry and exported the archived scene.
Both exports declared partial geometry and representation-only identities.
The original file checksums matched after the run. The harness exercised
the host loader and command-query bridge with built-in kinds. Desktop save
dialogs, runtime geometry plugins and automatic version binding are
outside this check.

A separate Linux run against BIMopen revision `145c4d540` built the
host and guest offline, registered the host's built-in kinds and opened
the distributed samples from read-only paths. The actual command produced
one save-file effect per sample. The harness checked the envelope marker,
both payload lengths and that each JSON array contained entries.

| Model | Capture bytes | Element entries | Geometry parts |
| --- | ---: | ---: | ---: |
| Garden | 646,819 | 327 | 302 |
| Villa Aurora | 1,839,022 | 594 | 597 |

These counts describe the host query at that revision. This run checked
capture generation and framing. The attachment and scene export evidence
above comes from the earlier run.

The saved-view dialog protocol was exercised separately using the same
host loader with controlled query answers. The plugin offered the
default and saved 3D choices, omitted a plan view, sent the chosen
numeric ID to `parts`, and returned a single correctly named file
effect for each successful choice. A plan view ID, a stale ID and a
string ID each returned an error with no save effect. This check covers
the component protocol. A separate Linux run used the actual host
query bridge on Garden and Villa Aurora. For each model it created two
named 3D views in memory and hid one element in the second view. Both
choices were offered, and the geometric parts for the selected element
were omitted only from the filtered capture. Element metadata remained
identical across the two captures, and both source files were
byte-identical after the run.

| Model | Full view parts | Filtered view parts |
| --- | ---: | ---: |
| Garden | 302 | 298 |
| Villa Aurora | 597 | 594 |

In a subsequent Linux run, BIMopen saved and reopened a temporary Garden
copy with the named view `Garden coordination`. The plugin generated a
646,966-byte version 2 capture from that reopened document. Versions
imported the same model copy, refused an explicit scope that disagreed
with the capture, and attached the capture to the exact imported
revision using the embedded scope. Repeating the attachment with its
matching explicit scope produced the same receipt. Export returned a
373,605-byte archived scene for that revision. The source sample was
byte-identical afterward. This run exercised the host command and CLI.
The desktop widgets and browser rendering of this particular scene
remain outside this run.

## Next delivery steps

1. Define the handoff for a headless BIMopen run that generates meshes from
   an exact retained model revision and supplies GUIDs, coordinate metadata,
   coverage and bounds. BIMopen Versions consumes it as a presentation artifact. BIMopen
   retains responsibility for generating geometry. Wire attachment already
   supports individual previews. The
   [editor service handoff](EDITOR-STDIO.md#archive-a-host-generated-scene)
   lets a supervising host attach the scene after saving a revision, while
   the service owns the repository. Production headless export and calling
   this handoff from the plugin require coordination with the host.
2. Qualify visual comparison using production plugin output and representative
   revisions with stable identities and complete scope coverage.
3. Implement and qualify multi-resolution spatial sets. Archived preview and detail
   support whole-model refinement, and the spatial viewer chooses blocks
   from the current viewport. A region can currently supply one geometry
   level per archived block. Add switching between coarse and fine
   geometry for visible or selected regions, including stable element
   selection across levels and explicit coverage while detail is pending.
4. Extend the single-revision checks on Garden and Villa Aurora to fixed
   revision pairs, and include a representative condominium. Record host
   geometry generation time, time to first usable view and selected detail,
   transfer size, peak browser and host memory, and pan/orbit and selection
   latency. Include cold and warm runs with model size, hardware, browser
   and coverage before making capacity claims.

The BIMopen provider and any shared cross-format viewer format still require
host coordination. Supporting one scene representation does not establish
cross-application semantic equivalence.

The broader direction for viewing non-model deliverables, including drawings,
reports, images, quantity takeoffs and project documentation, is recorded in
[project artifacts and format viewers](PROJECT-ARTIFACTS.md). The current scene
API covers model geometry only; it is not yet a multi-file project browser or
a general document-viewer contract.

### Executed offline transfer of a visual comparison pair

At source commit `d9590e8`, a fresh Linux replica received the two
archived Casa revisions from the sofa comparison through a local model
pull. The two retained scenes then travelled in a separate
1,511,393-byte carrier. The transfer stopped after its first block and
resumed with just the remaining block. After removing the source
carrier and manifest, the destination unpacked the two scenes from the
verified cache and installed them for their exact retained revisions.
Retrying the installation reused both existing files.

Both scenes exported from the destination matched the corresponding
sender scene byte for byte. The original source database and scene
files retained their checksums. Scene installation left the
destination's model references and storage witness unchanged. This
covers transport and exact installation of the comparison pair. The
original browser rendering and partial-geometry coverage are described
above.

The receiving replica was also opened in headless Chrome with WebGL 2.
When its local main branch was empty, the project selected the retained
received revision, showed the model entry and displayed a labeled
short identifier. The underlying selector retained the full reference.
A comparison between the local baseline branch and the received revision
showed one modified element, 58 unchanged elements and the previous
geometry overlay. The modified element could be selected from the
change list. Both host scenes remained partial.

### Compare a received Casa revision from the branch history

At source commit `d886f62`, a fresh Linux replica pulled the edited
Casa revision and its ancestor from a separate LocalDraft repository.
Both original portable scenes were attached by exact retained revision.
The sender was moved before the receiving WebUI started. In headless
Chrome with WebGL 2, the History action **Compare with working** opened
the received revision against its original ancestor on the selected
working branch. The partial comparison reported one modified element and
58 unchanged elements. The previous geometry overlay was visible and
the modified element was selectable from the list. Returning from the
viewer retained the selected working branch; reopening the repository
confirmed both reference tips were unchanged.

### Previous-geometry controls on the retained Casa pair

At `679bc21`, a disposable copy of the retained Casa comparison pair
was served locally and opened in headless Chrome with WebGL 2 through
SwiftShader. The partial comparison reported one modified sofa and 58
unchanged elements. Selecting the sofa exposed the controls to center on
its previous and current geometry. The browser exercised the all,
selected-only and hidden overlay modes and retained the sofa selection
after moving the view. Rendered page frames differed when the overlay was
hidden and when the view moved to the previous position. The Node suite
separately verifies the exact draw ranges for selected-only mode.

The local repository witness was unchanged. The copied repository,
temporary browser profile and build directory were removed. This run
covers the interaction on the retained partial Casa pair with software
rendering.
