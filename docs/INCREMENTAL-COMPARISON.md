<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Bounded incremental identity comparison

BIMopen Versions exposes a portable immutable-tree comparison and a native revision wrapper. They enumerate added, removed and modified opaque record identities while skipping compatible unchanged subtrees. They read structural nodes, not model value payloads. This identity-only API is a library primitive. The BIMopen importer, complete-snapshot diff and default integration profile 1 still process complete native snapshots. The separate [profile-2 integration workflow](INCREMENTAL-INTEGRATION.md) combines native endpoint proofs and a fully validated private base for bounded three-way whole-record planning; public structural reports alone cannot establish those proofs. The separate [native comparison API](NATIVE-COMPARISON.md) now uses the primitive to stage complete bounded native-record deltas and explicitly adopt their target into a validated session. A separate [native-session API](INCREMENTAL-NATIVE-SESSIONS.md) now applies bounded declared record batches after complete baseline validation. Editor feeds and semantic identity mapping remain unfinished.

## Library entry points

The portable API is reexported through `bimv_core::tree`:

```rust
pub fn visit_changes<O: Objects>(
    store: &mut O,
    before: Option<ContentId>,
    after: Option<ContentId>,
    limits: ChangeLimits,
    visitor: impl FnMut(ElementId, Option<ContentId>, Option<ContentId>) -> Result<()>,
) -> Result<ChangeReport>;
```

Its inputs are canonical treap roots from the same immutable object namespace. `None` means an empty tree. The provider implements `tree::Objects` and must bound allocations before returning object bytes; this API does not write through that provider.

The native-store API is:

```rust
pub fn visit_changes(
    &self,
    before: ContentId,
    after: ContentId,
    limits: tree::ChangeLimits,
    visitor: impl FnMut(ElementId, Option<ContentId>, Option<ContentId>) -> Result<()>,
) -> Result<tree::ChangeReport>;
```

The native inputs are immutable revision IDs, not tree roots or branch names. Both revisions and all traversed nodes share one pinned native read transaction. The wrapper checks the repository profile/project and rejects missing or foreign-project revisions, including when their claimed roots would otherwise compare equal. It uses the normal native storage health boundary. It neither changes branches nor writes model data or policy evidence.

Both APIs deliver callbacks in strictly increasing `ElementId` order:

| Before blob ID | After blob ID | Meaning |
|---|---|---|
| Absent | Present | Added record |
| Present | Absent | Removed record |
| Present | Different present ID | Modified record |

Equal blob IDs produce no callback. A present empty blob is different from an absent record. Returned IDs retain their full content identity; they are not decoded native object numbers, geometry, properties or original payload bytes. No ancestry relationship between the compared revisions is established.

## Shared subtrees and tree reshaping

The traversal aligns key intervals using deterministic treap priorities. It handles insertions/deletions that change the tree shape rather than comparing only corresponding left/right child positions. It creates no temporary split trees and writes no objects. Loaded nodes are hash/encoding checked and validated against their physical search-tree bounds, parent priority and depth.

Matching subtree IDs at compatible physical contexts skip the root object itself and all descendants. Equal nonempty whole-tree roots therefore require no tree fetches. If the same identity appears under changed physical bounds or ancestry, the relevant boundary paths are exposed rather than assuming its new attachment is valid. Repeated fetches are counted; there is no unbounded cache of every previously encountered node.

Skipping is deliberately narrower than full integrity verification. An absent or corrupt object can be inside an identity-skipped subtree, including its root, and remain unread. Blob payloads are never fetched or checked for presence, correct kind or hash. A successful report establishes the requested identity comparison under its input assumptions; it does not prove complete retained closure, adapter validity, semantic consistency, authorship, authorization, freshness or shared admission. Validate untrusted baselines and use full graph/record inspection when those properties are required. `visit_records` loads and validates the traversed value objects; it has a different scope and cost.

There is no fixed small-change complexity or latency guarantee. Reshaping, changed key ranges and physical context checks can require additional boundary work or repeated reads. Broad changes can traverse much of both inputs. Explicit limits bound the traversal work that is accepted.

## Limits and reports

`tree::ChangeLimits` has five independent caps:

| Field | Default | Scope |
|---|---:|---|
| `max_node_reads` | 1,000,000 | Node fetch calls, counting repeated reads |
| `max_read_bytes` | 128 MiB | Accepted encoded node bytes |
| `max_changes` | 100,000 | Successful change deliveries; checked before the next callback |
| `max_pending_work` | 2,048 | Maximum simultaneous comparison/emission tasks |
| `max_work` | 4,000,000 | Popped comparison/emission tasks, including empty/equal comparisons |

`ChangeReport` returns `nodes_read`, `node_bytes`, `work`, `peak_pending_work`, `equal_subtrees_skipped`, `max_loaded_after_depth`, `max_positive_skipped_depth_shift`, `changes`, `added`, `removed` and `modified`. The final three change categories sum to `changes`. A skipped-subtree counter counts comparison skips, not the unseen number of records below them. Identical nonempty roots still consume a comparison task; setting every work allowance to zero is not an equal-root success shortcut.

The native report/limits exclude the two bounded revision reads, native cache memory and callback work. Native structural reads cap encoded linear revisions at 4,238 bytes, merge revisions at 4,464 bytes under explicit DAG capability, and nodes at 118 bytes before copying their stored bytes. These ceilings do not turn traversal counters into physical disk-I/O or total memory limits.

The byte budget has an important failed-fetch boundary. Before a node fetch the traversal checks that at least the minimum canonical node length remains. Its exact encoded length is known only after the provider returns. One final bounded node can therefore be returned before a byte-limit failure even though its full size would exceed the remaining allowance. An unbounded custom provider could allocate more before returning; the portable caller must supply a suitably bounded provider. A failed operation returns an error, not a completed report of physical bytes read.

Caps do not bound filesystem reads performed by the storage health gate, provider caches, callback allocations, blocked I/O or elapsed time. A synchronous callback can run arbitrarily long while the native read transaction remains pinned. Callers needing short ownership periods should stage a bounded owned result, release the read view, and then invoke editor/plugin code. Cancellation is cooperative through callback errors and traversal checks, not a hard deadline.

## Physical-depth observations

Two comparison fields describe physical positions without loading skipped closure:

| Field | Meaning on successful comparison |
|---|---|
| `max_loaded_after_depth: Option<usize>` | Maximum physical depth of accepted loaded nodes on the after side, including boundary nodes exposed outside the logical comparison interval. Unread identity-skipped nodes contribute nothing. `None` means no after-side node was loaded, not necessarily an empty after tree. |
| `max_positive_skipped_depth_shift: usize` | Maximum positive after-minus-before physical root-depth shift among nonempty compatible identity skips, including logically clipped skips. Upward or unchanged positions contribute zero; zero does not prove unchanged shape or readable descendants. |

Roots are at depth zero, a leaf's depth is zero, and the last permitted nonempty node depth is 256. An empty tree has no maximum node depth. Equal nonempty roots can therefore return `max_loaded_after_depth = None` and shift zero while loading no nodes at all. Comparing a nonempty tree to empty loads no after-side nodes; comparing empty to a nonempty tree loads its after-side structure within the configured bounds.

With a privately retained, trusted maximum-depth bound `H` associated with the exact before revision, a caller can conservatively bound the after tree by taking the maximum of the loaded after depth and `H + max_positive_skipped_depth_shift` when nonempty skips occurred. Use checked addition and treat absent terms separately; do not apply the inherited term if no subtree was skipped. This can overestimate the actual result: `H` may come from an unrelated subtree that was removed, and maximum shift may come from a different retained subtree. A bound above 256 therefore requires further validation; it is not proof that the result is actually too deep. A missing trusted baseline cannot be replaced by arbitrary public report fields. Neither field permits silently carrying an old depth observation across a changed root.

Complete walkers provide a different observation. Portable `tree::visit_in_order_report` returns `TreeReadReport { records, max_depth }` after the entire structural walk succeeds. The existing `visit_in_order` count-only API delegates to that same walker; it does not perform a second traversal. Portable and native `visit_records` return `RecordReadReport { records, bytes, max_depth }`, deriving the depth in that same complete tree walk while also checking every delivered value under their provider/size contracts. Empty reports have `max_depth = None`, a single leaf has `Some(0)`, and an actual depth-256 tree has `Some(256)`. Any deeper required node, missing/corrupt content, limit or callback failure returns an error without a completed report; earlier callbacks remain provisional.

These are completed observations, not private baseline tokens, intrinsic subtree-height cache entries, authorization proofs or a revision-adoption operation. The separate native comparison/adoption layer combines them with privately retained revision evidence and native-envelope validation; copying these public fields cannot construct that evidence. Full structural/value inspection still has its own scope; complete retained-history closure, native adapter validity and lineage remain separate requirements.

## Separate native writer height facts

Protected native mutations have a separate private per-handle intrinsic-height cache, described in [tree edit limits](TREE-EDIT-LIMITS.md). Exact facts come from verified construction/structural proof or known same-shape value rewrites, with bounded per-write staging and publication only after guarded `Completed` success. Neither `ChangeReport` nor `TreeReadReport` is an input to that cache, and comparison does not hydrate it.

The cache does not participate in this identity traversal, complete record walks or full/transition verification. Identity skipping and native height reuse have different scopes; neither establishes fresh retained closure. A known old height must not be attached to a structurally changed session revision without a valid derivation. Unknown result height remains unknown until the required evidence is obtained. The separate native comparison/adoption layer supplies a private baseline, changed-envelope checks and explicit per-session adoption contract. It does not publish writer height facts or deliver an editor-following service.

## Partial delivery and caller publication

Callbacks are provisional until the API returns `Ok(report)`. A later missing node, malformed input, exceeded budget or callback error does not roll back earlier callback effects. The failing callback does not receive a successful completion acknowledgment; subsequent changes are not delivered.

For atomic consumer updates, privately stage a bounded batch and publish it only after successful traversal. On any error discard the batch or explicitly mark its earlier events incomplete. Do not advance an editor cursor, accept a complete comparison or publish a durable merged result from a prefix. Callback memory and downstream publication need their own limits and failure handling.

Native MVCC keeps the chosen revision/tree reads coherent even if a concurrent writer commits newer work. This does not authorize mutating either compared input through a portable provider callback, nor does it make a callback's external effects transactional. The comparison is read-only and supplies no write receipt.

## Native-record sessions and remaining editor integration

Projection-v1 native records retain namespaced original keys and opaque bytes. The separate [native-session API](INCREMENTAL-NATIVE-SESSIONS.md) now validates changed envelopes and final cross-table placement for declared batches, preserves untouched metadata/resources/journal bytes, and enforces mandatory codec markers. It starts from a completely validated private baseline; equal-subtree skipping or a manifest alone cannot establish that an otherwise generic core revision is a valid native model.

BIMopen import, complete-snapshot diff and default integration profile 1 continue to validate/materialize complete snapshots. The ID-only primitive does not establish a validated native baseline or directly publish an integrated result. The [bounded native producer/adopter](NATIVE-COMPARISON.md) separately checks changed envelopes and touched Saved/Recovered neighborhoods, returns every raw change independently of display sampling, and updates in-memory evidence only through explicit guarded adoption. The distinct [profile-2 integration workflow](INCREMENTAL-INTEGRATION.md) reuses one complete clean-saved base validation and bounded complete endpoint deltas to retain whole-record conflicts and choices, then explicitly publishes a resolved unvalidated request through an atomic model/workspace pair. Cold-open and per-process CLI calls still validate the complete base. None of these paths implements an editor event feed, permanent identity, dependency/geometry validation, missing-content network transport or shared review. See the [native adapter](BIMOPEN-ADAPTER.md), [local delivery plan](LOCAL-FIRST-DELIVERY.md) and [implementation status](IMPLEMENTATION.md) for their delivered and pending boundaries. Executed qualification and historical benchmark scope remain separate from these API descriptions.
