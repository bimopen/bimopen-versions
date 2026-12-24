# Recognized native references

The separate [incremental recognized-reference index](INCREMENTAL-REFERENCE-INDEX.md) maintains this partial profile through an owning Rust native-batch facade. The complete-audit APIs and CLI described here retain their full-scan behavior.

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

BIMopen Versions can inspect recognized references in clean saved BIMopen records and show direct incoming references to an element. This is an experimental, read-only prerequisite for dependent-change previews. It does **not** certify a complete dependency graph or make record-level integration semantically safe. Every report states `complete_reference_coverage: false` and `semantically_validated: false`; no writer accepts the report as validation evidence.

The opt-in [edited-resolution workflows](EDITED-RESOLUTIONS.md) also inspect before/candidate recognized consequences with bounded full scans. This diagnostic subset does not complete dependency coverage, cascades or semantic publication gating.

## Versioned interpretation

Reference profile 1 interprets explicit supported ElementId paths in native database codec 2, element-envelope schema 1 and named MessagePack records. The document header has its own inner `format: bimopen`, `version: 1` representation; this is distinct from database version 2. A missing/unsupported inner header profile produces unsupported diagnostics and no inferred header edges. Unsupported native archival versions still refuse through the existing adapter validator.

Recognized routes include host/type/level relations; wall top, attachment and stacked-parent references; explicit curtain/stacked-type collections; view/annotation/detail/schedule relations; selected view-range/work-plane/dimension enums; styles/fill patterns; and supported header tuple arrays/documentation routes. Paths name exact serialized fields. `[]` denotes each collection member and `[n]` a tuple slot. Repeated occurrences are retained as separate edges. Numeric IDs use exact `u64` values and decimal strings in JSON.

Only declared reference paths become edges. Heights, positions, counters, arbitrary integers, string values, unrelated nested fields, line-pattern numbers and opaque binary resources are never guessed to be element identities. Recognized targets are checked for presence and, where a route defines one, an expected kind set. The result distinguishes missing targets from unexpected kinds; these are findings under this inspection profile, not a complete native-model validity judgement.

Unknown kinds/enum variants, opaque metadata/resources and unmodeled couplings remain explicit. The catalog does not cover every nested field, implicit spatial effect, geometric constraint, material-name lookup, blob/family lifecycle or future schema addition. Even a record with recognized edges remains incompletely inspected. An existing local numeric ID does not establish permanent identity across independently created objects.

Malformed recognized reference fields, duplicate requested reference fields, unsupported framing, invalid UTF-8, negative/noninteger IDs and exceeded limits fail without a partial successful report. The borrowed navigator checks complete MessagePack framing and bounds before navigation; it rejects duplicate occurrences of requested struct fields. It does not certify uniqueness or semantics of unknown map keys.

## Library and CLI

`references::audit_snapshot(&snapshot, limits)` validates a complete clean snapshot and records its existing native-snapshot commitment. `repository::audit_references(&repository, revision, limits)` walks one exact pinned repository revision without materializing all native payloads; its report binds that revision and project. Both preserve source bytes and retain the same recognized graph for equivalent records. Dirty journals or journal headers refuse, including unchanged recovery state.

`ReferenceAudit` exposes nodes, full edges, sampled issues and unsupported diagnostics, and exact counts. `dependents(id)` returns **direct recognized incoming occurrences**, including header references. It is neither transitive deletion planning nor permission to delete, detach or renumber objects. Edges are ordered by target, source and path. Issue sampling follows that order. Unsupported observations are sampled during traversal and then sorted: truncated sample subsets can differ between raw-key snapshot order and repository tree order, while totals/full recognized edges agree. Display limits do not limit graph construction.

```sh
bimv bimopen references project.bimv REVISION
bimv bimopen references project.bimv REVISION --dependents-of 42 --limit 100
bimv bimopen references project.bimv REVISION --limit 0 --max-reference-diagnostics 0
```

The command returns the summary, samples, exact direct-dependent count when requested, truncation flags and `read_only: true`. It prints no raw native payloads. A report with missing/unknown references is still a successful inspection, not a certification. `--limit` samples up to 1,000 entries per list; zero returns counts only.

## Resource boundaries

Native adapter record/key/value/total-byte bounds remain in force. Reference defaults independently cap one million elements, four million recognized edge occurrences, 256 MiB of logically charged owned graph/diagnostic bytes, 256 bytes per copied kind and 1,000 samples per diagnostic family. Before copying graph keys/kinds or growing owned vectors, the builder charges those logical entries. Allocator/tree-node overhead, vector spare capacity, caller-owned snapshots, core caches and the native validator's separately bounded identity accumulator are outside that graph counter; it is not a process-RSS limit.

One parser ledger is shared across every recognized record and every repeated navigation. Defaults cap ten million visited nodes, one GiB of encoded navigation reads, 50 million framing/UTF-8/comparison work units and a hard maximum depth of 64. Repeated field lookup can revisit the same bytes and consumes the same budget again. The parser borrows spans without creating a MessagePack DOM. Its counters exclude the initial native-validation pass, graph insertion/sorting and JSON formatting. Graph work is separately bounded by element/edge/sample capacities; ordering uses bounded `O(E log E)` work. No end-to-end latency guarantee follows from these limits.

CLI overrides are `--max-reference-elements`, `--max-reference-edges`, `--max-reference-staged-bytes`, `--max-reference-kind-bytes`, `--max-reference-diagnostics`, `--max-reference-nodes`, `--max-reference-bytes`, `--max-reference-work` and `--max-reference-depth`, alongside existing native adapter limits. Larger projects need explicit appropriate allowances; this addition does not qualify default ten-million-object availability.

The separate [indexed native-rebase facades](NATIVE-REBASE.md#indexed-mapped-candidate-sessions) maintain the mapped candidate during guarded whole-record replay. Qualified resource/reference closure, ordinary integration index adoption, maintained-index impact previews, edit-impact/cascade rules, conflict-resolution gating, geometry checks and editor overlays remain unfinished. The complete-audit APIs and CLI here retain full-scan behavior; recognized indexes do not establish semantic validity. The full collaboration and reliability requirements remain in the specification and roadmap.

## Executed synthetic scale checks

The [frozen-source reference measurements](benchmarks/native-references-2026-10-24.json) cover 100k, 500k, 1M and 10M saved objects, up to 24,999,993 recognized occurrences. Each case checks every graph node, occurrence, reverse-reference ID and native payload, with separate independent streaming regeneration after the native process. These are minimal named reference-shaped records with one opaque resource, not editor-loadable buildings or geometry qualification. All results retain `complete_reference_coverage: false` and `semantically_validated: false`.

Explicit element/edge/staging/parser and raw-record allowances are recorded per case. The unmodified defaults refuse all four fixtures at the navigation-work cap; they return no successful partial graph. Larger measured cases therefore do not imply default availability. A zero-edge-cap refusal also preserves head, root and storage witness. No production limits or writer acceptance policy change.

Full portable, reopened-native and reused-handle audits rebuild the graph and are timed separately from complete oracles. The 101 mixed-target lookup/JSON samples reuse an already checked graph and serialize at most 64 occurrences; their quantiles are not full-audit latency. Whole native-process RSS includes setup/import/caches and native oracles, excludes the later Python process and is not isolated graph memory. See [benchmark boundaries and tables](BENCHMARKS.md) for exact observations. Maintained incremental indexes, semantic admission and editor workflows remain unfinished.

## Executed real-copy checks

Two retained native copies were imported into separate disposable repositories and inspected with the final CLI. Their original file hashes and repository witnesses remained unchanged. These are recognized-reference observations for those copies, not geometry or full dependency qualification:

| Copy | Raw records | Saved element IDs | Recognized occurrences | Missing targets | Unexpected kinds |
| --- | ---: | ---: | ---: | ---: | ---: |
| Building copy | 251 | 247 | 291 | 0 | 0 |
| View copy | 253 | 249 | 298 | 0 | 0 |

The source hashes are `6a3f8fe4efe08a1c6ab9fd54b627488fe711bac737985c6a3525a37954a5f9ba` and `e0d9213a599fa1de9470f4bc3b83e2e63b31f65c1d8a96d07a05de0a5cd604a8`, respectively. Unsupported observations remain present and both reports retain incomplete-coverage flags. No timing, large-model capacity or other-platform runtime claim follows from these checks. Automated suite and target-check evidence is recorded in [implementation status](IMPLEMENTATION.md).
