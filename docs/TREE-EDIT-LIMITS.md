<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Tree edit depth and work limits

GitB's deterministic persistent treap has a fixed `tree::MAX_DEPTH` of 256. The root is at depth zero, so at most 257 nonempty node levels are permitted. Empty children beyond the last permitted node do not add a level. Initial bulk construction checks the resulting depth before returning a root.

## Inherited structure and edits

`tree::set_with_budget` preserves the depth invariant of a valid inherited tree. The caller must supply a structurally valid baseline, and its `Objects` implementation must verify content hashes on reads. This is not complete validation of arbitrary inherited storage, search ordering, priorities or value closure. Use complete repository verification when that evidence is required.

Changing the value of an existing key preserves tree shape and follows only its lookup/rewrite path. A no-op or deletion with no more than one surviving child needs no additional subtree depth proof: the surviving child moves shallower. These cases do not consume the additional shape-read allowance, although ordinary path reads and writes still occur.

An insertion that promotes a new key can push retained descendants deeper even when the split path itself is short. A deletion with two children can similarly deepen a retained subtree during joining. Both cases now check the final physical depths of the affected results, including descendants that split/join did not read. The proof reads structural nodes, not value payloads, and retains a traversal stack rather than a complete visited-key map. It rejects a result exceeding the fixed bound.

This fallback can scan an entire affected subtree: one promotion or two-child deletion can require O(N) additional structural reads. A batch can repeat such scans. Incremental path copying does not imply logarithmic work for every edit or for adversarial identifiers. No height summaries are added to the canonical node encoding by this check.

## Shared allowance and failure

`tree::EditBudget::default()` allows 32,000,000 additional shape-node fetch attempts. `shape_reads()` and `remaining_shape_reads()` report that allowance's counters. Charges apply before fetching nonempty proof nodes and count repeated fetches; ordinary edit paths, payload bytes, page I/O, caches and other operation work are excluded. The allowance is neither a wall-clock limit nor a process-memory bound.

The portable `tree::set` convenience call creates a default allowance for one edit. A caller performing multiple edits must use `set_with_budget` with one shared `EditBudget`; resetting it for every change defeats the operation-wide ceiling. A custom portable caller can select an allowance with `EditBudget::new`.

Native draft changes share one fixed default allowance of 32,000,000 across their request. An atomic paired commit shares it across both requests. Fresh signed realization and offline-intake catalog construction also use that fixed request-wide allowance. Exact draft/signed transition reconstruction shares the fixed allowance across each reconstructed request. These writer and request-replay allowances are not changed by maintenance options.

Complete signed-history verification instead takes `MaintenanceLimits::max_shape_reads`, also defaulting to 32,000,000, and shares it across the entire realization loop rather than resetting it for each descriptor or change. The CLI exposes `--max-shape-reads` wherever shared maintenance arguments are accepted: verification, backup/restore, storage recovery and exchange. A larger explicit history-pass allowance can accommodate repeated structural proofs across retained edits; it neither raises the fixed tree-depth bound nor relaxes other validation. Separate full snapshot inspections each own their history-pass allowance. Existing maintenance deadlines, temporary overlay limits, changeset limits and storage checks remain separate and still apply.

Exhaustion returns a limit error. Native callers must abort the surrounding transaction on any failure and must not publish a root, branch update or durable-success receipt. A portable object store can retain unreachable immutable objects written before failure; the returned root must not be published on an error. The check does not rebalance trees, change priorities or silently raise the depth ceiling.

## Existing history and measurement boundary

Canonical node, revision and request bytes remain unchanged. Previously retained excessive-depth history is not automatically rewritten or accepted under a relaxed profile: complete verification refuses an excessive tree height. A path-only operation is not a scan of every inherited descendant and cannot establish that an otherwise unvalidated old tree is valid. Diagnosis and explicit recovery must preserve that distinction rather than treating a successful point lookup as full validation.

The [initial native-session report](benchmarks/incremental-native-sessions-2026-10-23.json) and [streaming-baseline report](benchmarks/streaming-native-sessions-2026-10-23.json) name implementations preceding this additional result-depth proof. Their recorded timings remain historical evidence for those exact sources; they do not measure the new promotion/deletion fallback or prove an adversarial worst-case bound. No new performance or production-stability qualification is implied by this guide.
