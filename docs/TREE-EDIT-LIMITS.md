<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Tree edit depth and work limits

BIMopen Versions's deterministic persistent treap has a fixed `tree::MAX_DEPTH` of 256. The root is at depth zero, so at most 257 nonempty node levels are permitted. Empty children beyond the last permitted node do not add a level. Initial bulk construction checks the resulting depth before returning a root.

## Inherited structure and edits

`tree::set_with_budget` preserves the depth invariant of a valid inherited tree. The caller must supply a structurally valid baseline, and its `Objects` implementation must verify content hashes on reads. This is not complete validation of arbitrary inherited storage, search ordering, priorities or value closure. Use complete repository verification when that evidence is required.

Changing the value of an existing key preserves tree shape and follows only its lookup/rewrite path. A no-op or deletion with no more than one surviving child needs no additional subtree depth proof: the surviving child moves shallower. These cases do not consume the additional shape-read allowance, although ordinary path reads and writes still occur.

An insertion that promotes a new key can push retained descendants deeper even when the split path itself is short. A deletion with two children can similarly deepen a retained subtree during joining. Both cases now check the final physical depths of the affected results, including descendants that split/join did not read. The proof reads structural nodes, not value payloads, and retains a traversal stack rather than a complete visited-key map. It rejects a result exceeding the fixed bound.

This fallback can scan an entire affected subtree: one promotion or two-child deletion can require O(N) additional structural reads. A batch can repeat such scans. Incremental path copying does not imply logarithmic work for every edit or for adversarial identifiers. No height summaries are added to the canonical node encoding by this check.

## Private native height cache

Protected native writers can reuse exact intrinsic subtree heights through a private cache associated with one physical `NativeDatabase` handle. Heights count edges: a leaf has height zero. A subtree of height `h` at its new physical depth `d` fits only when checked arithmetic proves `d + h <= 256`. A previous absolute depth is never reused as an intrinsic height. Public portable `tree::set`, `set_with_budget` and `build` use the uncached path.

Facts are derived from exact child structure during initial bulk construction, complete bottom-up affected-subtree proofs, or same-shape value rewrites whose old height is already known. A value rewrite with unknown height remains path-only; it does not force a full scan merely to fill the cache or invent a height. Split/join paths derive new facts only from known exact child results. A cache hit still checks placement at the new depth, so a warm subtree cannot bypass the fixed ceiling.

There are at most 65,536 committed entries per native handle and 65,536 staged entries per write transaction. These are logical entry ceilings, not byte limits or RSS estimates: map/heap capacity, allocator overhead, active recursion, native caches and payloads remain separate. Bounded admission favors higher intrinsic heights, with content identity as the tie-breaker; it is not a recency guarantee. Eviction or a declined entry changes only which subsequent proofs run cold. Traversal retains exact child results directly while composing a parent, so eviction cannot turn an unknown child into an empty child or alter a computed height.

Opening or restoring another physical native handle starts cold; project identity alone does not share or import facts. Missing entries use the same bounded structural fallback. Capacity-zero operation and fallible allocation-reservation failure preserve cold behavior; a disabled staging area may still read valid committed facts. Advisory mutex failure disables reuse rather than becoming a durability error. Contradictory exact-height claims are internal integrity failures, not permission to select whichever height fits. No native/file/object-provider work runs while a cache lock or staging borrow is held.

Staged facts can serve later changes in the same native transaction, including both requests of an atomic pair. They become shared only after native commit, final marker/count validation and durable independent `Completed` publication have succeeded. Drop, failed second requests and uncertain outcomes publish no stage. The shared-cache merge happens outside the floor lock and is advisory: a failed optimization merge cannot turn an already completed durable write into a misleading no-write result. Exact retained retries publish no new shape stage.

The cache assumes a valid inherited treap and the existing hash-verifying native object path. An intrinsic height does not prove that skipped descendants are currently present or readable, nor that values, search ordering, native envelopes or semantic dependencies are valid. Full repository verification, complete record traversal, canonical backup/restore/recovery verification and exact draft/signed transition reconstruction remain independent and uncached. Their budgets and closure checks still apply. A public depth report or imported summary cannot construct a private cache fact.

This optimization does not establish logarithmic work for every edit. Cold handles, eviction, allocation fallback and broad/adversarial changes can still cause O(N) proofs or exhaust the shared allowance. The separately scoped [cached structural report](benchmarks/cached-structural-edits-2026-10-23.json) measures six warm commits and a separate reopened-handle promotion/deletion pair at 100k, 500k, 1M and 10M opaque records. It includes complete initial/final payload oracles at every size and independent uncached transition proofs. Those selected synthetic observations do not bound arbitrary edits or isolate cache memory; reopening clears private facts without flushing native/OS caches.

## Shared allowance and failure

`tree::EditBudget::default()` allows 32,000,000 additional shape-node fetch attempts. `shape_reads()` and `remaining_shape_reads()` report that allowance's counters. Charges apply before fetching nonempty proof nodes and count repeated fetches. A trusted native height hit performs no proof-node fetch and consumes no shape-read attempt; its new placement is still checked. Ordinary edit paths, payload bytes, page I/O, caches and other operation work are excluded. The allowance is neither a wall-clock limit nor a process-memory bound.

The portable `tree::set` convenience call creates a default allowance for one edit. A caller performing multiple edits must use `set_with_budget` with one shared `EditBudget`; resetting it for every change defeats the operation-wide ceiling. A custom portable caller can select an allowance with `EditBudget::new`.

Native draft changes share one fixed default allowance of 32,000,000 across their request. An atomic paired commit shares it across both requests. Fresh signed realization and offline-intake catalog construction also use that fixed request-wide allowance. Exact draft/signed transition reconstruction shares the fixed allowance across each reconstructed request. These writer and request-replay allowances are not changed by maintenance options.

Complete signed-history verification instead takes `MaintenanceLimits::max_shape_reads`, also defaulting to 32,000,000, and shares it across the entire realization loop rather than resetting it for each descriptor or change. The CLI exposes `--max-shape-reads` wherever shared maintenance arguments are accepted: verification, backup/restore, storage recovery and exchange. A larger explicit history-pass allowance can accommodate repeated structural proofs across retained edits; it neither raises the fixed tree-depth bound nor relaxes other validation. Separate full snapshot inspections each own their history-pass allowance. Existing maintenance deadlines, temporary overlay limits, changeset limits and storage checks remain separate and still apply.

Exhaustion returns a limit error. Native callers must abort the surrounding transaction on any failure and must not publish a root, branch update or durable-success receipt. A portable object store can retain unreachable immutable objects written before failure; the returned root must not be published on an error. The check does not rebalance trees, change priorities or silently raise the depth ceiling.

## Local cache qualification

Seventeen private cache tests cover exact height composition, entry ceilings and admission, duplicate non-growth, owner association, abort/eviction, conflicting facts, poisoned mutexes and simulated allocation-reservation fallback. Three guarded lifecycle regressions check shared publication only after `Completed`, no aborted-stage publication, cold reopen, contradictory-fact refusal and uncached full verification detecting required node/value corruption despite warm facts. Existing uncertain-commit injection also checks that no shared shape fact is published on failure.

Five public native tests include a 10,000-record fixture with an independently selected interior global-priority winner: insertion promotes a root with two children, deletion restores the exact original canonical root, and complete row oracles verify preserved history. Reopening forces a cold structural proof; subsequent resident facts avoid that full scan in the tested fixture. Value-only updates distinguish known-height transfer from cold path-only work, and a failed second paired request cannot warm the next transaction. A deterministic 200-operation mixed sequence additionally compares selected native roots with an independent portable uncached canonical build and checks old/current rows, exact transition proofs, retries, heads and witnesses.

These are local correctness and read-work checks. Simulated reservation refusal is not real allocator exhaustion; fixture results are not universal speed, memory, target-runtime or large-building qualification. The complete integrated test count and separately scoped platform checks are recorded in [implementation status](IMPLEMENTATION.md).

## Existing history and measurement boundary

Canonical node, revision and request bytes remain unchanged. Previously retained excessive-depth history is not automatically rewritten or accepted under a relaxed profile: complete verification refuses an excessive tree height. A path-only operation is not a scan of every inherited descendant and cannot establish that an otherwise unvalidated old tree is valid. Diagnosis and explicit recovery must preserve that distinction rather than treating a successful point lookup as full validation.

The [structural-edit report](benchmarks/structural-edits-2026-10-23.json) measures the uncached result-depth proof in its named implementation, including complete structural scans for each measured promotion/deletion. It predates the private native height cache and does not measure its warm-hit, eviction or cold-fallback behavior.

The [initial native-session report](benchmarks/incremental-native-sessions-2026-10-23.json) and [streaming-baseline report](benchmarks/streaming-native-sessions-2026-10-23.json) name implementations preceding this additional result-depth proof. Their recorded timings remain historical evidence for those exact sources; they do not measure the new promotion/deletion fallback or prove an adversarial worst-case bound. No new performance or production-stability qualification is implied by this guide.
