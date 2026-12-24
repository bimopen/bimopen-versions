<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Format-independent adapter contract

Status: **contract version 1 design baseline, accepted on 2026-10-24; initial portable implementation available**. The user resolved A-01 through A-04 and added GUID-keyed BIMopen projection 2, an optional future field-merge proposal capability and scoped incremental validation. The [public Rust module](../crates/bimv-core/src/adapter/mod.rs) implements the record boundary, bounded canonical declaration/record codecs, reusable conformance checks and opaque adapter. BIMopen now has raw record views through the contract, including an unchanged projection-1 reader, and its existing sessions share core-owned retention/retirement services. The sketch below explains responsibilities rather than replacing the actual API. Advancing generic record sessions and atomic model/followup storage services are implemented; consolidation of legacy orchestration, the remaining in-repository adapter refactor and host integration remain unfinished. Executed qualification and measurements are recorded in [implementation status](IMPLEMENTATION.md).

## Ownership and scope

BIMopen Versions owns opaque records, canonical trees, revisions, branches, multi-parent history, record-level three-way comparison/conflicts, explicit integration, exchange, limits and durability. It must not interpret application field names, object placement, file headers, working journals, geometry or native numeric IDs.

An adapter owns its file codec, schema, migrations, record identities, recognized references, document-wide rules, descriptions and optional model validation. BIMopen knowledge will ultimately belong to a `bimopen-bimv` crate in its host repository. It remains in `bimv-bimopen` inside this repository while proving the contract. Shared format adapters may later live in a separate repository, one crate per format. Other applications may own their adapters. **No crate transfer or new adapter repository is authorized by this plan; both require the user's later go-ahead and host coordination.**

The opaque adapter belongs in `bimv-core`. It must have no dependency on a format adapter. External adapters should depend only on the published portable contract and receive core services through that contract, rather than importing private repository internals. The initial implementation location is proposed as a public portable `bimv_core::adapter` module; extracting a small separate contract crate is an explicit packaging decision, not a prerequisite for the design.

The contract is a versioned Rust source interface. It does not promise a stable Rust binary ABI or dynamically load code named by a manifest. Stable foreign-language bindings or IPC need their own explicit, versioned boundary when required. Native file access and editor event bindings remain outside the portable record layer.

## Records, declaration and reconstruction

A record has `RecordAddress { namespace: bytes, key: bytes }` and opaque value bytes. Namespace and key are length-framed, compared bytewise and bounded independently. They are not implicitly UTF-8, paths, field names or integers. Present empty bytes differ from deletion. Duplicate addresses within a snapshot or batch are errors, never last-write-wins. Equal payload bytes at different addresses do not merge object identities. Core projection must check collisions against the complete original address, including any truncation into existing internal key widths.

Every new contract-managed model revision must commit an adapter declaration through its authoritative model root. The declaration includes:

- Stable adapter ID and implementation version.
- Contract version, record projection version and native payload/read/write version.
- Identity scheme/version and caller-established document lineage, with its limitations.
- Reconstruction capability, reference-schema identifier/version/fingerprint and declared coverage.
- Optional description, incremental-input, scoped candidate-validation and field-merge proposal capabilities.

These version axes are independent of repository storage capability, integration history encoding and rebase decision encoding. A display name cannot choose a decoder or identity policy. Unknown versions may remain stored, backed up and exchanged as opaque history; interpretation, migration and model materialization must refuse without a registered compatible reader. No silent downgrade or import-time plugin execution is allowed.

The first contract covers one adapter/model per model revision, with its declaration committed through the model root, preserving existing core revision encodings. Workflow/catalog revisions retain their own metadata. A literal new field in old revision bytes would change IDs and signed/request preimages and is not an in-place refactor. Multi-artifact model revisions are outside this first scope.

**Structured adapters preserve exact records: the same addresses and the same bytes for every record. Only the opaque adapter promises exact original file bytes.** A structured file's physical container framing, page layout and unused bytes are outside the record guarantee. Export followed by independent decomposition must reproduce the exact supported record view without dropping unknown supported records or resources. An in-memory adapter supplies the same record contract directly; it need not create an intermediate file.

The adapter must not introduce a second original BIMopen container copy or reconstruction capsule. Its current raw-row preservation is the relevant starting point, while native-file layout remains an implementation detail of the host codec. Hashes alone do not prove that a reconstructed structured file contains the expected records: conformance independently decomposes the output and compares the complete address/value set. Structured record preservation still does not imply semantic validity or that an external host preserves unknown data through its own load/edit/save cycle.

## Small Rust surface

The following sketch specifies responsibilities, not compilable signatures or a wire encoding. Supporting types are bounded contract types; none is a full materialized `NativeSnapshot` or an application database handle. The source API and its canonical codec have separate fixed-vector tests; this sketch is not a serializer specification.

```rust,ignore
pub trait ModelAdapter {
    fn descriptor(&self) -> AdapterDescriptor;
    fn identity(&self, record: RecordRef<'_>,
                cx: &mut OperationContext) -> Result<IdentityClaim>;
    fn references(&self, record: RecordRef<'_>, out: &mut dyn EdgeSink,
                  cx: &mut OperationContext) -> Result<ReferenceCoverage>;
    fn describe(&self, record: RecordRef<'_>, out: &mut dyn DescriptionSink,
                cx: &mut OperationContext) -> Result<()>;
    fn validate_candidate(&self, records: &dyn RecordSource,
                          cx: &mut OperationContext) -> Result<ValidationOutcome>;
}

pub trait FileAdapter: ModelAdapter {
    fn decompose(&self, input: &mut dyn ByteSource, out: &mut dyn RecordSink,
                 cx: &mut OperationContext) -> Result<DecompositionReport>;
    fn recompose(&self, records: &dyn RecordSource, out: &mut dyn ByteSink,
                 cx: &mut OperationContext) -> Result<ReconstructionReport>;
}

pub trait IncrementalAdapter: ModelAdapter {
    fn validate_batch(&self, base: &dyn RecordSource, batch: &RecordBatch,
                      cx: &mut OperationContext) -> Result<ValidationOutcome>;
}

// Reserved optional shape only; no field-merge implementation in this step.
pub trait FieldMergeProposer: ModelAdapter {
    fn propose_fields(&self, base: RecordAlternativeRef<'_>,
                      ours: RecordAlternativeRef<'_>,
                      theirs: RecordAlternativeRef<'_>,
                      out: &mut dyn ProposalSink,
                      cx: &mut OperationContext) -> Result<FieldMergeOutcome>;
}
```

`ModelAdapter`'s optional operations have explicit default outcomes: references `NotInspected`, description a bounded generic address/hash label, validation `NotValidated`. Neither an empty edge list nor `Ok(())` establishes complete references or semantic validity. Capability declarations are checked against actual operation results. `FileAdapter` and `IncrementalAdapter` are optional capabilities; an in-memory host need not invent a file parser, and a file-only codec need not pretend to produce a live document change feed.

`FieldMergeProposer` is reserved as an optional capability and is **not to be implemented in the initial contract/conformance/opaque-adapter work**. Its absence means `NotSupported`. `RecordAlternativeRef` explicitly represents present records versus absence at the same logical address, without conflating an empty value with deletion. A future proposal binds the exact base/ours/theirs inputs, address, adapter/schema versions and bounded proposed record bytes. Every proposal is `NotValidated`, even if a heuristic found no field collision. It becomes a selected conflict resolution only through an explicit user choice bound to those exact inputs/proposal and current guards. It must never be automatically accepted, written or used to label a candidate semantically valid. A later independent validation result remains separate evidence; it does not retroactively validate the proposal operation itself.

`OperationContext` shares one caller-owned cancellation/deadline and cumulative record, key/value, input/output, edge, traversal and staging limits across callbacks. Lengths are checked before allocating or retaining caller-controlled data. Streams permit bounded borrowed reads and output; repeated seeks/decoding consume work budgets. Limits do not certify a third-party adapter's total RSS or preempt arbitrary host calls. Adapters execute trusted host code in the initial Rust integration, not a sandbox.

Adapters propose data and diagnostic results. Core-owned staging, private prepared evidence, exact guards, receipts, reference movement and durability remain necessary for publication. A public validation report, descriptor, hash, signature or adapter name is not writer authorization. No adapter directly mutates a branch or bypasses storage health checks.

## Identity, references and validation

`IdentityClaim` distinguishes permanent birth identity, lineage-scoped identity that may be reused, and representation-only addressing with no object identity. Claims state the scheme/version and reuse/delete-recreate limitations. Repeated imports of the same source under the same declared lineage and versions must give identical record addresses; this does not prove that unrelated files with equal numeric IDs contain the same objects. Automatic cross-document identity reconciliation is not supplied by hashing record keys.

OBJ/STL indices and opaque chunk offsets must not be promoted to permanent object identity. A format adapter must either retain host-provided identity/lineage evidence or declare the limitation and retain ambiguous concurrent additions as conflicts. Display labels do not establish identity.

Typed reference occurrences contain source address, target address or explicit unresolved external target, bounded adapter-owned relation tag and occurrence/path evidence. Repeated occurrences are preserved deterministically. The core treats relation/path tags as opaque. Coverage explicitly distinguishes `NotInspected`, `Partial` and complete coverage within a named schema/scope; unsupported kinds, unknown versions and unresolved external resources remain visible. A partial extractor must never gate publication as if it proved complete dependency closure.

The BIMopen host will supply permanent per-element GUIDs, its generated reference schema with version/fingerprint, and batches from the document in memory. BIMopen Versions must consume those host-owned declarations and must not invent permanent identity, infer GUIDs from local numbers, or generate a competing reference schema. The GUID format and the old-numeric-to-GUID correspondence come from the host integration, not a guessed engine migration. Historical local-numeric identities remain explicitly limited in their existing encoding.

**BIMopen projection 2 uses the permanent element GUID as the element record key.** The adapter/host supplies its canonical key representation and the mapping needed to read old local-ID state; the engine treats that key as opaque identity bytes. Renumbering local numeric IDs after a merge, rewriting local references and assigning native table placement belong to BIMopen. The engine must not allocate or infer replacement local IDs. Projection 1 remains readable with its original address mapping, bytes and identity limitations; reading it never silently converts it to GUID keys. Header/resource/other non-element addresses remain adapter-defined, not automatically GUID-shaped.

The future BIMopen adapter must receive that generated schema instead of a second handwritten truth in BIMopen Versions. A host-schema mismatch or unsupported schema refuses a complete-coverage claim. The current recognized-path catalog remains legacy adapter knowledge until a coordinated host export exists; moving it into a generic trait does not fix drift by itself.

`ValidationOutcome` distinguishes `NotValidated`, `Invalid` with bounded diagnostics, and validation within an explicitly named version/scope. Structural checks and semantic validation are separate. Existing `semantically_validated: false` and incomplete-reference observations remain false through wrappers, rebases, export and exchange. Semantic checks cannot be inferred from clean record-level merging. A validator must consume the exact staged candidate and declared dependencies; serialized reports do not become reusable private proof.

Post-merge validation **may inspect only touched elements and their affected dependents** when the adapter declares incremental-validation capability and the reference schema/coverage required to determine that scope. Its report must name the candidate and baseline, touched set, affected dependency scope, adapter/validator version, schema version/fingerprint, and coverage actually checked. This is scoped validation, not an implicit complete-model certificate.

The conformance harness checks reported schema version and fingerprint
against the adapter declaration and rejects coverage above the declared
capability. For incremental fixtures it also checks the report's baseline
and declaration against the submitted batch. The fixture still supplies
the independent expected candidate and affected sets.

The adapter owns the affected-closure rules, including deleted/replaced relationships from the before state, new relationships in the candidate and any document-wide invalidation. If its schema or coverage cannot justify the affected scope, it must explicitly require broader validation or report the unvalidated remainder; it cannot return empty dependents as proof that no other element is affected. The core must not infer application dependency semantics or turn partial scoped success into `semantically_validated: true` for the whole model. Existing adapters retain their current false/unvalidated status until a real qualified validator is provided.

## Incremental sessions

Native `RecordEditSession` checks a complete generic-record baseline once, captures exact project/branch/revision/declaration and prepares bounded batches through point reads thereafter. An adapter or editor supplies generic `RecordBatch` entries; no complete model reread is required for each preparation. Its checked snapshot is the sole revision/summary, and opaque `PreparedRecordBatch` values bind the actual owner, original base, request and checked resulting totals. No public constructor, mutable request access, Clone or Deserialize creates preparation evidence. Declaration changes require a fresh session. Additional adapter checks may inspect bounded dependencies and must report their cost and coverage; accepting core batch data does not itself implement an adapter/editor feed. The stateless `NativeRecordSnapshot` helpers remain available without acquiring a parallel session cursor.

`native::import_file_model` connects any `FileAdapter` to the generic initial-model importer. It requires the caller's committed declaration to exactly match the adapter descriptor, stages the complete record projection before publication, verifies the adapter's reported record count against observed sink calls, rejects unread trailing input, and releases operation-owned staging after success or refusal. The ordered temporary record index and its in-memory batch share the same `OperationContext` staging cap; the payload spool has its separately configured disk cap. A mismatch or adapter refusal publishes no model. Structured adapters preserve exact records, while only the opaque adapter promises exact source-file bytes. Import does not run semantic validation or certify identity claims.

Direct consuming `StagedRecordSave::import` and `replace` calls also release
their exact logical index, pending batch, delta-index and decoded-row staging
charges once the owned scratch data is discarded, on success and refusal.
They preserve staging reservations that belonged to the caller before the
save operation. A host that abandons an unconsumed save calls `discard` with
the same operation context to release its retained reservations.

`native::export_file_model` binds a `FileAdapter` to a checked snapshot's committed descriptor, recomposes through the bounded output sink and verifies the returned record count. Any bytes written before an adapter or count error are provisional and must be discarded by the caller. Atomic destination-file publication remains an explicit host/CLI operation; the generic core does not buffer an entire model or assume a filesystem path.

Native `SessionOwner` supplies repository/full-format capture, opaque in-process association, sticky retirement and shared retained-operation RAII leases. Existing BIMopen sessions, comparisons, indexes, journals and rebase children use this pool; historical owners share limits but receive distinct associations. Public native summary/prepared types retain their identities. The owner supplies checked retained-request/pair lookup and guarded single-model/pair LocalDraft writing, including independent verification of raced outcomes. BIMopen intent admission, ordinary model batches and atomic model/journal completion use these services alongside the generic sessions. They do not carry a revision cursor, model proof or prepared-operation constructor: a caller-built request remains ordinary LocalDraft input, not adapter or shared admission evidence. The existing native cursor/evidence remains authoritative for its legacy wrapper, while the generic session owns one checked current snapshot. Integration/rebase orchestration still requires consolidation; application journal framing and recovery interpretation remain adapter-owned.

Generic `NativeRecordSnapshot::visit_record_changes` now compares two completely checked snapshots in the same repository handle, with the exact same declaration and captured capabilities. It emits borrowed raw before/after records and their projected BLOB commitments, checks complete decoded addresses, and skips unchanged interiors. One caller operation context cumulatively admits structural hashes, task work and bounded payload reads/decoding across calls; refusal, cancellation or deadline invalidates provisional diagnostics and releases only the comparison's own payload staging. Structural pending tasks remain separately bounded by `ChangeLimits`; provider caches and process RSS are outside that staging account. Existing ID-only visitors delegate through the same walk with unchanged counters and read ordering.

`RecordEditSession::open_merge` validates the base, ours and incoming
snapshots together from one pinned native read. It binds them to the same
project, exact declaration and current repository format. Verified
subtrees can reuse a bounded in-call summary, with the full content ID,
key bounds, root key and height checked at each placement. Each model
occurrence pays its logical record, input and metadata charges. Work
charges reflect verification performed in the pinned read. On a cache
miss, the reader checks the complete subtree and its projected records.
This path issues the same private snapshot types used by the ordinary
record planner. The cache is dropped before return.

`RecordEditSession::plan_merge` now retains a private complete union of both checked endpoint deltas for contract-managed structured records. It borrows the session's single current snapshot and the explicit base/alternate snapshots, binds their exact declaration and capabilities, and keeps only addresses plus three projected BLOB commitments. Classification uses the common whole-record kernel; concurrent additions remain explicit conflicts even for equal content. One shared lifetime lease grows before retaining each address, so fresh contexts cannot reset pending limits. The caller context cumulatively bounds both passes and owned staging; separate affected-record/plan-byte and per-pass structural limits remain explicit. Borrowed row visits are provisional and cannot create a candidate or publication evidence.

`RecordMergePlan::prepare_candidate` now requires a Rust request bound to the exact project, declaration and base/ours/theirs revisions. Every conflict needs exactly one explicit whole-record choice or complete edited payload; duplicates, foreign addresses, missing choices and choices on automatic rows refuse. Selected source envelopes are reread under bounded pre-hash/decode admission and checked against the plan's exact address/BLOB commitments. Unchanged selections are omitted; present-empty values remain distinct from deletion. Resulting whole-model totals are checked against the session's captured bounds.

The immutable candidate retains its original request, context and separately bounded buffers under the session's shared lifetime pool. It may outlive the plan or owner; fresh contexts do not reset its reservation. Preparation accounts input, output, work, records and staging cumulatively and releases its own transient reservations on success/refusal. Same-owner borrowed inspection counts deletions too, checks context continuity and format readiness, and never adopts a cursor. Empty outcomes remain explicit candidates: a later guarded integration/rebase policy must decide revision versus Skip. The candidate itself has no writer or ordinary prepared-edit conversion; an explicit atomic pair facade is available separately, without automatic publication or a persisted generic decision codec. Candidate results remain `NotValidated`; field-level proposals remain reserved only.

The record planner refuses opaque exact-file and representation-only inputs; their approved whole-artifact resolution remains separate. Identity-bearing addresses and lineage come from the host declaration. Reusable IDs retain their declared ambiguity; record classification proves neither permanent birth nor cross-document correspondence, ancestry, dependencies or model semantics. No GUID/schema is synthesized, and no field proposal is generated. Existing projection-1 views cannot acquire an invented root declaration to use this new-model helper. Legacy handlers remain in place pending their explicit contract-reader/workflow consolidation.

This is representation comparison, including for opaque data, not merge preparation or publication evidence. It never enables automatic per-chunk opaque merging, synthesizes identity/schema or maps different declarations. Checked endpoints do not turn a skipped interior into a new corruption scan. Generic record-plan ownership and candidate preparation are available for new contract-managed models. `RecordEditSession::apply_workflow_step` now shares plan creation, choice-bound candidate preparation, and typed atomic completion across Integration and LinearReplay. The CLI uses this API for `finish` and every `replay-run` step; its resumable sequencing and separate explicit publish remain intact. This API consumes exact host-provided snapshots and does not add format semantics, migrate legacy workflows, or claim semantic validation.

Core `SessionOwner` now also supplies exact retained merge/pair lookup and atomic DAG-model/linear-completion publication. Both existing DAG integration handlers use these services. Adapter codecs build bounded completion frames outside the writer; the core stamps only the already checked CID slot. Binary followups retain the original 32-zero-byte interface. For existing textual completions, `FixedRevisionFollowup::from_hex_templates` compares host-built zero/ff probes, accepts exactly one differing 64-byte lowercase CID window and normalizes both frames before writer entry. Other zero runs are not guessed or interpreted as slots. Core canonical encoding/storage work remains bounded inside the native writer; no host codec/callback runs there.

Retained hits independently verify the exact model transition and completion under the host's original verification limits before fresh guards. Partial model-only history remains explicit and neither partial direction permits implicit repair. Fresh publication retains the actual selected-parent proof, full captured format and both branch preconditions; no fallible operation follows a genuinely fresh acknowledgment. Raced historical results are independently verified and never move later heads. These storage services add no generic workspace/decision codec or model/publication proof from public diagnostics. Generic model/completion publication has its ordinary LocalDraft pair facade, and the W-01 coordinator advances replay steps with audited resumable checkpoints. `RecordEditSession::apply_workflow_step` now owns the common structured-record planning, candidate preparation, and typed Integration/LinearReplay completion path. Legacy interpretation, status transitions and validation absence remain adapter-owned; editor hosting, semantic validation and legacy migration remain unfinished.

The historical single-parent integration handlers (profiles 1 and 2) also use the fixed completion service. `retained_pair_bounded` and `publish_pair_bounded` preserve separate model and completion verification ceilings while the native repository bounds the combined transaction. Host builder errors remain host errors outside the writer. Caller limit refusal does not invalidate a healthy owner. Existing model/completion bytes, single-parent policies, explicit manifest-only unchanged results and writer defaults remain unchanged.

Raw `SessionOwner::capture_history` can observe exact retained storage facts after a branch name disappears; it checks the branch name and complete repository capabilities without requiring that name to exist. It provides no model, freshness or branch-existence proof, does not recreate references, and cannot bypass fresh writer branch/CAS guards. Strict session capture still requires a live branch. Profile 1 preserves its original history checks and writer entry even for retries; profile 2 preserves retained lookup before fresh history-room guards. The earlier retained-first description applies to the handlers that already had that policy, not a new ordering imposed on profile 1. Full-snapshot profile 1 still materializes complete native snapshots; shared storage services do not make it incremental.

Each batch binds its transaction ID, original base/declaration and exact present/absent preimages. Replacement bytes and deletion are distinct. The commitment being checked must be explicitly named: existing BIMopen `expected_record` commits the projected core BLOB, not merely raw native payload bytes. Retrying the same transaction returns the original outcome; changed input under that transaction refuses. A stale, foreign or format-mismatched baseline does not gain authority from a public summary.

Preparation uses the caller's cumulative operation context and finishes with cancellation/deadline checks. Transient staging is released on success and refusal while lifetime request buffers remain charged to the owner's pending leases; fresh contexts cannot reset those leases. Exact retained outcomes are checked before current-base guards and never rewind the session. Commit is a separate explicit atomic boundary bounded by the captured repository writer/verifier limits; it has no adapter callback or operation-clock preemption. Only a genuinely fresh durable acknowledgment advances the already computed revision/totals, with no fallible reads, callbacks, allocations or deadline checks afterward. No editor consumption acknowledgment or semantic validation is inferred.

Generic `prepare_pair` consumes a private model preparation and retains an ordinary LocalDraft followup template under the same owner. A caller-specified `RevisionSlot` identifies 32 zero bytes in a replacement value; only the core's fixed-width stamp binds the actual saved model CID inside the writer. Canonical request shape, distinct branches/transactions, combined limits and slot bounds are checked before publication. The immutable template and both publication copies are covered by conservative lifetime retention; operation staging and work remain separate. A failed preparation consumes/releases the supplied model preparation, and no transaction is reserved.

`PreparedRecordPair` exposes no mutable request, public constructor, Clone or Deserialize. Historical pair lookup occurs before current-base checks, refuses model-only retention and does not rewind the cursor; completion-only retention is rejected atomically by the writer. Two exact historical outcomes are facts, not proof of original atomic pair origin or authorship. Raw storage helper inputs do not mint model or admission evidence. The generic helper adds no durable intent format, pending-queue discovery or restart-token serialization: hosts retain/reconstruct their exact original input and own their journal protocol. BIMopen keeps its existing journal bytes, intent proof and recovery codecs. Protected integration/rebase workspaces still require their own guarded APIs; ordinary pair publication cannot bypass them.

`RecordEditSession::prepare_merge_pair` consumes the private generic candidate, validates a binary-32 host completion template and retains both requests under the same lifetime pool. It requires explicit DAG capability and distinct ours/theirs revisions; no native declaration, identity or schema is synthesized. Model buffers and their original lease move without copying. Preparation is cumulatively charged/cancellable, and failure releases the consumed candidate plus pair reservations. The returned private pair exposes no mutable request, constructor, Clone or Deserialize.

`retained_merge_pair_receipt` checks original exact outcomes before cursor/fresh-parent guards and refuses model-only completion. `commit_merge_pair` additionally requires explicit unvalidated local opt-in. On a miss it checks the current private cursor, then obtains complete selected-parent evidence under separate graph/maintenance limits before the atomic writer. This storage phase has no caller-operation clock preemption and may scan full models; prior sparse preparation does not imply sparse publication. The parent observation is inherited, not a fresh certificate against later physical corruption in unread immutable bytes. Genuinely fresh ACK advances only precomputed revision/totals infallibly; historical/raced outcomes never adopt or rewind the cursor.

Empty record changes with two distinct revisions still create an explicit two-parent merge and completion. Genuine rebase Skip remains a different workflow policy. This helper publishes ordinary LocalDraft model/followup data, not a protected workflow state or shared admission. Hosts own completion meaning, original-input retention and restart/discovery; the helper defines no journal/decision/workspace codec, editor consumption or migration/default cutover. Typed generic workflow consolidation and unified replay remain unfinished.

An editor change feed, consumption acknowledgment, save artifact and working journal are adapter/host responsibilities. The generic engine must not encode Element/Type/View placement, native header prerequisites or journal-clearing rules. The conformance oracle compares incremental results with complete independent decomposition; benchmarking only the incremental path cannot establish correctness or end-to-end latency.

## Core-owned conformance suite and opaque adapter

The reusable suite lives in `bimv_core::adapter::conformance` and exercises adapters through the public contract. Every adapter must prove exact declared record preservation and its supported identity/version behavior. Reports distinguish passed checks from `NotSupported` and `NotExercised`; they are evidence for supplied fixtures, not an aggregate certificate. Optional capabilities have mandatory corresponding tests when advertised; an in-memory-only adapter explicitly declares file I/O unavailable and cannot claim file reconstruction. Each advertised supported version is tested within these declared capabilities:

| Requirement | Required evidence |
|---|---|
| Exact record recomposition for structured adapters | Independent literal records/files, empty/binary/unknown payloads; decompose the reconstructed file and compare every original address/value/count. Container-file layout is not compared. In-memory-only adapters prove the same exact record preservation directly. |
| Exact file recomposition for the opaque adapter | Complete output length and hash equal every original byte, including empty files. Record equality alone is insufficient for this capability. |
| Stable declared identity | Two independent imports under the same lineage/versions; equal address sets, explicit reuse/identity limitations and no fabricated cross-document identity. |
| No missing/duplicate records | Independent expected key/value/count oracle; duplicate addresses, projected-key collisions, deletion and present-empty cases. |
| Deterministic references | Repeated runs/order perturbations preserve typed occurrence results and coverage; unknown data never upgrades partial coverage. |
| Declared validation scope | Optional validators bind the exact candidate and their actual full or incremental scope; touched/deleted relationships, dependents, schema mismatch and uncovered remainders cannot become a false whole-model validity claim. |
| Limits | Exact/one-below count, namespace/key/value/total/input/output/edge/work/staging bounds; cancellation and deadlines; refusal before publication and before oversized allocation. |
| Incremental equivalence | Full independent decomposition equals baseline plus batches; stale/foreign inputs, exact retry and changed same-transaction input refuse correctly. |
| Version compatibility | Literal fixtures written by previous supported versions; exact old addresses, manifests, request bytes and record values; unsupported versions preserved opaquely but not interpreted. |
| Actual retained history | Real repository commit/read/full verification/backup/restore with original source removed; exact retry and unchanged active heads on refusal. |

For structured output, `check_file_case_with_oracle` requires a caller-supplied independent `RecordReconstructionOracle`; its decoded output must match the complete literal record oracle. Merely reusing the adapter's own decoder can hide paired encoder/decoder faults. The convenience self-roundtrip `check_file_case` therefore leaves structured record reconstruction `NotExercised`. For opaque files, independent whole-input/output byte equality establishes exact-file reconstruction. Supplying a second trait object alone does not prove implementation independence. Retained-history and real incremental sessions need their own qualification; file-only checks explicitly leave them unexercised.

For adapters declaring whole-candidate validation, `check_candidate_validation_case` verifies the candidate against the independent record fixture, invokes the validator under the same bounded context, and compares its exact `ValidationOutcome` with the caller-supplied oracle. The report retains expected and actual outcomes; in particular, matching `NotValidated` remains `NotValidated`, not proof of validity. Unsupported validation is reported as `NotSupported` without invoking the callback. This is fixture evidence only and does not qualify every model, schema, version or validator build.

For adapters declaring incremental batches, `check_incremental_equivalence_case`
compares a supplied batch with independent complete before and after record
fixtures. It checks every addition, deletion and changed value, including
present empty values, and verifies exact projected preimages. Batch order is immaterial. The check refuses
missing, redundant or duplicate changes. Use this check on batches emitted
by the host and compare the fixture projections independently. Host capture,
branch and declaration bindings, durable publication and exact retry still
require separate tests.

For adapters declaring incremental validation, `check_incremental_validation_case` first checks the baseline against the independent record fixture, then accounts and passes the caller-supplied batch under the same bounded operation context. It compares the exact diagnostic outcome with the independent fixture; a matching `NotValidated` remains an unvalidated result, never a semantic-validity claim. Undeclared incremental validation is reported as `NotSupported` without invoking the callback.

The opaque adapter uses deterministic bounded byte chunks, an explicit empty-file manifest, original length and complete file digest. Chunking policy is versioned. Addressing by chunk position/content is representation identity, not stable model-object identity. The approved first implementation uses fixed-size chunking; insertions may change many later chunks and no content-defined reuse or performance result is promised.

Recomposition must verify every required chunk/order/length and the complete artifact digest. Missing data cannot become an empty file. Diff reports binary/chunk changes. References are `NotInspected`; model validation is `NotValidated`. The approved initial conflict policy is whole-artifact base/ours/theirs/explicit replacement, with no automatic concurrent binary or semantic merge.

The initial opaque codec writes `GBOF` profile 1 with fixed ordinal chunks, a versioned chunk size, original length/count and SHA-256 digest. Its default chunk size is 256 KiB. Reading uses the stored chunk size; a different current write preference does not reinterpret existing chunks. Decomposition grows one bounded chunk buffer geometrically; reconstruction verifies the complete inventory before streaming ordered bytes and checking the final digest. Output remains provisional until success. Preferred chunk size must fit the caller's value cap even for empty input.

`opaque_diff::compare_files` verifies both complete files before emitting differences and retains only fixed-block fingerprints. Diff block size follows the current adapter preference and may differ from stored chunk boundaries. It scans both files, uses staging proportional to the number of comparison blocks and debits both reconstructed streams from the shared output budget. A callback error, cancellation or deadline invalidates the call's diagnostics. The [opaque file commands](OPAQUE-FILES.md) expose exact byte saving, comparison and restoration through ordinary local draft history.

## Historical readability and one future workflow

Current histories are actual compatibility inputs, even while the project is experimental:

| Existing encoding | Preserved interpretation |
|---|---|
| BIMopen projection 1 | Existing project-bound manifest, `gbbr` envelope, namespaced key mapping and exact raw bytes. Native numeric identity remains caller-lineage-scoped. |
| BIMopen projection 2, future writer | Permanent host-supplied element GUID keys; local-ID renumbering/reference rewriting remains in the host. This new projection is not an in-place rewrite of projection 1. |
| Integration histories 1 and 2 | Original complete/delta workflow records and request domains; existing single-parent outcomes remain single-parent. |
| Integration histories 3 and 4 | Original DAG parents and edited alternatives, including retained replacement bytes and historical receipts. |
| Native rebase adapters 1 and 2 | Original decision/context domains, mappings, empty-result skips, edited bytes and original transaction/retry semantics. |
| Core linear/DAG revisions | Original canonical bytes, IDs, parent order, request commitments and signatures. |

Dispatch legacy readers using actual committed format evidence, never a current CLI flag or a guessed latest adapter. A bounded legacy reader may return a generic record view while retaining the original IDs and bytes. It must not insert a new manifest into an old root or claim previously absent metadata was originally stored. A new representation requires an explicit new revision with retained parents/provenance and a verified old-to-new mapping; no history rewrite, silent migration on open or pruning.

The initial BIMopen bridge exposes `SnapshotRecordSource` over borrowed raw rows and native `LegacyRecordSource` over retained projection-1 roots. Namespace is the original one-byte native key tag; key is its unchanged payload. Their concatenation is exactly the legacy key encoding. Neither view writes a generic declaration into history. Numeric element/type/view/family addresses retain lineage-scoped reusable identity; metadata, binary resources and journal addresses carry representation identity. A raw view does not validate schema, saved state or dependencies. Contract reference results remain `NotInspected` and model results `NotValidated`; existing legacy reference APIs retain their separate incomplete coverage. These views do not provide a new file codec, GUID migration or editor feed.

The adapter's `workflow::history::inspect` selects a live workspace head once; `inspect_at` accepts an explicit retained revision. Both discover integration profiles 1–4 from their actual state key/prefix and route that immutable revision to the original complete typed reader. They refuse absent, ambiguous, misplaced or unknown encodings. Cold inspectors no longer reread a later head after selecting metadata. Original typed diagnostics remain distinct; snapshot-plan commitments and native placement groups are not reinterpreted as generic delta decisions or record addresses.

Discovery adds four bounded point probes, at most 64 KiB of returned state bytes outside existing typed-history counters; the selected reader retains its original quota scopes. The broad existing edited-workflow limits also cover the narrower historical readers. Complete captured repository capabilities are checked again before returning. Native cold sessions still need the target branch name. These are read-only observations, not schema, identity, semantic-validation or publication evidence. No CLI mode/default, writer, codec, stored declaration or history is changed. Complete historical normalization and the contract-managed workflow/replay binding remain unfinished.

`workflow::history::inspect_rebase_at` reads an explicit guarded native
replay genesis and checkpoint. The audited plan selects adapter 1 or 2
with native codec 2 and projection 1. The original core reader verifies
the retained transition chain and selected model closure under its own
bounds. At an Active checkpoint, a retained current decision is
preflighted against the corresponding native codec and context commitment.
The report borrows its original payload bytes and exposes the original
introduction predecessor, native plan commitment and choice count.
Ready and Cancelled checkpoints expose their state without a current
decision. Earlier choices remain accessible at their own Active
checkpoints. Published checkpoints include the exact original reference
event. The reader audits the Ready prefix, the canonical event and
namespace, the completion receipt and guarded request, and the closures
named by the event's Present predicates in one pinned read. This works
after live refs advance or are replaced by received aliases. These
observations establish recorded inputs and lifecycle state.
Applying choices still requires reconstruction and validation of the
native candidate. CLI selection, stored formats and writers keep their
existing behavior.

The [common status command](STRUCTURED-WORKFLOW-CLI.md#inspect-an-older-workspace)
now exposes these original readers alongside structured status. It
selects a genesis-based reader using the committed reserved keys, then
audits the selected workspace with that reader. Legacy integration uses
its original workspace name and an exact checkpoint. The result keeps
the native plan and completion domains explicit. This read path leaves
the choice, finalization, replay and publication handlers tied to their
original persisted formats.

Consolidation proposal, before removing anything:

1. Freeze the contract and its declaration rules; add core conformance and the opaque adapter.
2. Make the in-repository BIMopen implementation use the contract while running existing literal projection/workflow/rebase fixtures unchanged.
3. Provide one generic start/inspect/resolve/finalize and rebase orchestration path; adapters supply record interpretation and optional validation, not separate copies of branch/history engines.
4. Route old workspace/decision encodings through explicit legacy readers. Test old-to-new boundaries and preserve original request/receipt meanings; do not auto-publish migrations or upgrades.
5. Propose which experimental CLI switches/writers can be deprecated, with equivalent new behavior and verified recovery/export paths. Obtain the migration decision before deleting any route or codec.
6. Prepare the coordinated host transfer only after the in-repository adapter passes conformance. Repository moves and shared format-adapter creation remain separately gated by the user.

The next orchestration extraction is proposed in the following bounded stages; none removes a route or freezes another persisted profile:

- Separate one core record-plan/candidate driver from adapter-owned classification and validation. Bind exact project, declarations, endpoints, addresses and decision inputs. A public diagnostic plan or validator report must not construct private publication evidence. Legacy native placement grouping and clean-overlay checks stay with their adapter; replacing them with address-only merging would change existing behavior.
- Normalize historical workflow observations through explicit bounded readers while retaining their original codec/request domains. Integration 1/2 single-parent results remain single-parent; 3/4 retain both parents. Edited bytes, original decision introduction, old transaction identities and unknown history remain explicit. Missing old declarations cannot be synthesized as historical facts.
- Share candidate preparation and atomic completion through the existing guarded writer services. A generic workflow must never call an ordinary model-session commit and then save its workspace outcome separately. Paired journals, merge-parent proof and workflow completion retain their actual atomic guards, retained-first outcome verification, lifetime leases and infallible fresh acknowledgment handoff.
- Route both native rebase decision codecs through one replay driver around the existing guarded core workspace. Preserve deliberately distinct original-source and mapped-candidate revisions, genuine Skip without a model revision, cancellation, historical completion lookup and exact retry after later progress. Keeping two meaningful endpoint cursors is different from duplicating the authoritative state of one session.
- Qualify each legacy reader/handler and the replacement driver with fixed old history, source-deleted backup/restore, complete record oracles, pending/operation boundaries and failure/publication races. Only then propose new-workflow creation defaults and legacy writer deprecation for the user's migration decision. Active/Ready historical workspaces must not become unresumable because a new facade exists. No switch, writer, codec or default is removed by this proposal.

The portable `adapter::merge` kernel now supplies shared conservative whole-record classification and exact alternative selection for existing complete and delta BIMopen paths. It treats concurrent additions as explicit conflicts even for equal content and rejects explicit choices on automatic rows. Native placement grouping/decoration and edited-key checks remain adapter-owned. This reduces duplicated decisions without changing historical encodings. Generic plan/candidate ownership and the W-01 replay coordinator are implemented. `RecordEditSession::apply_workflow_step` shares generic record-plan creation, choice-bound candidate preparation and typed atomic Integration/LinearReplay completion; the CLI's `finish` and `replay-run` both use it. Public diagnostics cannot construct private publication evidence, caller model/operation admission still bounds equality work, and the workflow remains explicitly unvalidated without host validation evidence.

The incremental native candidate implementation now has one preparation engine for integration profiles 2/3/4 and both native rebase adapters. Borrowed compatibility policies keep original request/choice domains, accounting units and Empty-versus-integration-revision semantics; no writer, codec or default was removed. Core owns the canonical request-length allowance. Native interpretation and historical policy differences stay in the adapter. This native compatibility consolidation remains separate from generic plan/candidate ownership for new contract-managed models.

The two historical native rebase facades now delegate to one private replay driver. Its codec/choice policies preserve the original decision/context bytes, sorted inputs, family-specific staging units and candidate preparation; public session, prepared-step, choice and outcome types remain distinct wrappers. One control flow owns Active-checkpoint guards, shared pending leases, source/mapped endpoint separation, retained decision introduction, Apply/Skip, uncertain-storage retirement and infallible acknowledgment. Indexed diagnostics use that same driver. This is native compatibility consolidation inside the adapter, not a new contract-managed rebase format, schema or generic declaration. The core-owned W-01 workflow codec and typed LinearReplay lifecycle are implemented; contract-managed structured records can use `RecordEditSession::open_merge`/`plan_merge`, `Repository::prepare_workflow_candidate` and `RecordEditSession::advance_workflow_replay` without BIMopen-specific fields. New format adapters still need their own import/export and host-facing route; legacy-reader normalization remains unfinished.

### W-01: proposed common workflow persistence

Status: **Option A accepted by the user on 2026-10-29. The portable codec, typed lifecycle, guarded native genesis, checked choice updates, candidate preparation, atomic native Integration completion, native LinearReplay Apply/Skip, final replay publication and native cancellation are implemented.** A-01 through A-04 remain accepted. This proposal addresses the previously open workflow encoding, without changing the portable adapter contract or reopening historical coexistence.

The core also exposes a bounded replay coordinator for callers that already
provide the host-specific prepare/apply callback. It checks an exact transaction
pair for every remaining source step, audits every returned checkpoint, reports
the last confirmed progress after a partial failure, and stops at `Ready`.
Each step remains independently durable; retry starts at the reported exact
checkpoint, and publication remains a separate explicit operation. The
coordinator does not infer format semantics or claim semantic validation.
The structured CLI uses this coordinator for explicit multi-step replay and
returns a resumable checkpoint when the host-facing record workflow encounters
an unresolved choice.

Future delivery criteria apply to both alternatives:

- Desktop, CLI and a future optional web client use the same Rust engine and application operations. A versioned transport/API representation is separate from the canonical persisted workflow bytes; a browser need not decode or manufacture private preparation evidence.
- The workflow binds opaque namespaced records and the exact root-committed adapter declaration. Native BIMopen, IFC and other future CAD/BIM formats supply their interpretation through adapters, without format-specific fields or application identities in the workflow engine.
- A web request's actor name, validation flag or diagnostic report is not authentication, authorization or publication evidence. Any future application gateway must reconstruct/check original inputs and enforce the same guarded core operations; local unsigned drafts retain their explicit attribution limits.
- Choosing A adds no user, branch or discipline-count restriction. Actual resource bounds, permissions and multiuser deployment still require implementation/qualification. Multidiscipline coordination can retain distinct versioned models and explicit references; model/lineage/declaration boundaries must not be silently collapsed.
- Supporting multiple adapters does not establish cross-application semantic equivalence. Different declarations remain incompatible for direct record merging until an explicit, verified interoperability/mapping policy exists. Host identity/reference schemas must not be invented to bridge that gap.
- Optional web implementation and cross-application interoperability remain outside the current implementation goal. These are compatibility criteria, not authorization to build either subsystem or move/create adapter repositories now.

**Accepted option A — one tagged workflow schema.** One core-owned versioned workflow schema for newly created contract-managed operations, with an explicit operation kind for Integration or LinearReplay. Use one bounded canonical binary envelope and one whole-record choice representation; the operation kind selects parent/Skip/state rules, not another format-specific integration profile. Adapters provide record interpretation and declared optional validation through the existing contract. They do not define another history engine.

| Component | Proposed retained meaning |
|---|---|
| Common context | Workflow schema version, operation identity/kind, exact project, root-committed adapter declaration CID and branch roles. No invented adapter identity, lineage, GUID or schema. |
| Selected inputs | Exact immutable endpoints and ordered source-range context where needed; complete corresponding declarations must agree. Existing opaque whole-artifact resolution stays separate from record merging. |
| Choices | Exact context plus namespaced address, complete base/ours/theirs/delete choice or explicitly edited record bytes. Missing, duplicate, foreign and automatic-row choices refuse. Field proposals remain reserved and unimplemented. |
| Integration completion | Actual model CID, exact resolved predecessor/request context and both ordered model parents. A genuinely unchanged result still records integration; DAG capability activation remains explicit. |
| Replay completion | Original source and mapped result remain distinct; Applied records one model parent and a mapping, while genuine Skip records a mapping without inventing a model revision. |
| Validation | Explicit NotValidated by default and the existing unvalidated local opt-in. Declared scoped validation must name its coverage and affected closure; a serialized report is not private publication evidence. |
| Publication/retry | Protected same-handle prepared state, complete captured format, exact branch/CAS guards and atomic model/completion. Retained-first lookup, independently verified raced outcomes, refusal of partial repair and infallible fresh-ACK handoff. |

**Reviewed alternative B — not selected.** Shared context and choices with separate operation states. Keep one generic record/preparation/storage engine, but give Integration and LinearReplay distinct, small state codecs. Both reference the same immutable operation context and use the same record-choice codec. Each operation payload schema covers its immutable inputs, states and mappings; its version evolves explicitly and independently of the common context; there is no per-format or per-application workflow family.

Both alternatives share this application boundary. The diagrams are proposals, not implemented web or interoperability components:

```text
CLI / desktop / future optional web
                 |
        Versioned application API
                 |
          One Rust core engine <----- Format adapters
                 |
          Persisted operation data

A: one workflow schema version       B: shared context/choice versions
   Workflow v1                          Context v1 + Choices v1
      |                                      |
      +-- Integration                        +-- Integration payload v1
      +-- LinearReplay                       +-- Replay payload v1

Both reuse immutable records/trees, guarded atomic writes and retained history.
Neither diagram adds a second storage engine or a canonical CAD/BIM format.
```

Illustrative responsibilities of the accepted option:

```text
OperationContext v1
  project + operation + kind under the common workflow schema version
  exact adapter declaration CID + selected-inputs CID + branch roles

RecordChoice v1 -> OperationContext CID
  exact step/endpoints + original introduction
  namespaced address + explicit whole-record selection/edited bytes

Integration state
  immutable selected inputs; Active / Finalized / Cancelled states
  states reference OperationContext and exact completion facts

LinearReplay state
  immutable source-range inputs; states and Applied/Skipped mappings
  states reference OperationContext, source index, mapped tip and mapping digest
```

The immutable selected-input record is encoded first and has no back-reference to the context that commits its CID, avoiding a content-address cycle. Context, choices and operation records live in the existing immutable versioned trees; there is no second authoritative event journal. Context references share the existing model data. Workflow completion and its model effect must publish in the same atomic native transaction in either design. The engine must rederive actual context, transition and model evidence; public context/state/choice data is not a prepared-operation certificate. A reader accepts only explicitly supported schema, kind and record combinations, and refuses unknown combinations without executing adapters or silently skipping history.

| Concern | Option A: tagged schema | Option B: shared context, typed states |
|---|---|---|
| Core engine and format boundary | One shared engine; format semantics stay in adapters. | The same shared engine and boundary; two operation validators are not two storage engines. |
| Compatibility axes | One main workflow-schema version and tagged operation bodies; a global envelope change can couple compatibility policy. A disciplined reader can still preserve earlier kinds. | Common-context, common-choice and two explicit operation-payload versions. More supported-version combinations must be bounded and tested. |
| State-specific changes | A replay change is specified within the common tagged schema. | A replay-only payload change can leave the integration payload version unchanged; context changes still affect both. |
| Existing code | Requires an explicit bridge from current rebase plan/state/mapping into the shared union. | Makes separate rebase/integration payload boundaries explicit. Existing guarded algorithms can also be reused under A; B is not uniquely able to reuse code. |
| Failure and security | Exact immutable inputs, protected guards, checked versions and atomic completion are mandatory. | The same guarantees; independent body versioning must never become independently committed model/workspace effects. |
| Large models | Content sharing, sparse record preparation, complete-parent verification and retained limits determine cost. | The same dominant costs. Separating metadata codecs is not evidence of a speed or memory improvement. |
| Historical compatibility | Existing readers/handlers and explicit later cutover remain required. | The same historical obligations; extra codec modularity does not remove compatibility debt. |

| Alternative | Advantages | Disadvantages |
|---|---|---|
| A: one tagged schema | Fewer public compatibility/version axes; one workflow format to document and qualify; fits the priority of avoiding artificial profile growth. Integration and replay can still have separate, strictly typed Rust state machines. | Changes to the outer schema need coordinated compatibility handling; the tagged format can grow; unrelated operation changes can share a release/version boundary. Old readers still need support. |
| B: shared context and separate payload schemas | Integration/replay payloads can evolve independently; state-specific encoding boundaries are explicit; useful if operation protocols truly need independent release cycles. | More version combinations and decoder/compatibility tests; extra manifest/body consistency rules; shared-context changes still affect both. No automatic performance or reliability improvement. |

Engineering assessment for review: **A is the simpler starting point for BIMopen Versions's stated consolidation priority**, unless independent operation-payload evolution becomes a demonstrated requirement. A tagged union can contain separate strictly typed states; it need not be a flat bag of optional fields, duplicate algorithms or weaken state validation. B remains a valid alternative, with a real version-combination cost. Current rebase algorithm reuse is possible in both designs and does not by itself decide the persistence layout. This assessment explains the accepted direction; it is not a measured performance result.

The existing rebase plan's `adapter_profile`, `native_codec` and `projection` fields do not commit the full generic adapter declaration. Option B therefore cannot reinterpret old bytes or merely rename those fields. New declaration-bound records need an explicit codec/binding and retained legacy interpretation; current guarded branch/history algorithms can be shared behind that boundary. Neither option supplies host GUID/schema mappings or enables a generic workflow today.

Keep integration profiles 1–4 and native rebase decision codecs 1/2 readable and resumable through their existing guarded handlers. Their original namespaces, request/choice commitments, state bytes, parent order and transactions are never relabeled as the new schema. Native placement groups are not silently converted to independent generic addresses. A historical model lacking a declaration cannot acquire one merely by being opened.

New-schema qualification must cover literal byte vectors, malformed and unknown versions, all operation states, source-deleted restore, complete independent record oracles, outstanding/cumulative limits, cancellation/deadlines, stale/foreign inputs, both partial directions and publication races. New creation remains explicit during qualification. Existing CLI creation defaults and writers stay available; switching defaults or removing a route still requires the separate migration/deprecation decision already required by A-04.

**Accepted decision W-01: implement A, one core-owned tagged workflow schema shared by Integration and LinearReplay, retaining distinct typed state machines and shared record/storage algorithms.** B is retained here as the reviewed, unselected alternative. The decision authorizes design/implementation of the generic codec, not a claim that it is already available or qualified. Existing writers/defaults and histories retain the A-04 safeguards; the later migration/deprecation decision remains separate. Host GUID/schema projection changes remain separately coordinated and cannot be inferred by the engine.

The current internal CLI mode/preflight cleanup is preparatory consolidation only. It does not deliver the generic path, remove formats or change old defaults. Unrelated feature growth remains stopped while the ordered contract/conformance/adapter consolidation proceeds. Steps are reviewed in batches with green tests before each signed commit; no commit count or automated/agent review is presented as independent human review.

#### Implemented workflow data

The portable `bimv_core::workflow` module defines five record types
under the common workflow schema. All begin with ASCII `GBWF`, a big-endian u16
version (1), a u8 record tag and a u8 kind tag. Kind 0 is Integration and kind 1
is LinearReplay. Integers are unsigned and big-endian. A field marked
`bytes` is a u64 length followed by exactly that many bytes. Project and
operation identifiers are 16 bytes each. Digests and revision CIDs are 32
bytes each. The codec rejects trailing bytes and unknown tags or versions.

| Tag | Kind | Ordered body |
|---|---|---|
| 0 Inputs | Integration | Base, target parent, incoming parent. The parents must be distinct. |
| 0 Inputs | LinearReplay | Boundary, original tip, onto tag (0 pinned or 1 observed), observed branch if present (bytes), onto revision, u32 source count and source revisions in oldest-first order. |
| 1 Context | Integration | Project, operation, adapter declaration digest, Inputs digest, then target, source and workspace branch names (bytes). |
| 1 Context | LinearReplay | Project, operation, adapter declaration digest, Inputs digest, then source, candidate, archive and workspace branch names (bytes). |
| 2 Choice | Integration | Context digest, the three Integration input CIDs, then the common choice tail. |
| 2 Choice | LinearReplay | Context digest, zero-based u32 source index, original parent, original revision, mapped parent, then the common choice tail. |
| 3 State | Integration | Context digest, phase tag and phase payload. |
| 3 State | LinearReplay | Context digest, u32 next source index, mapped tip, mapping digest, phase tag and phase payload. |
| 4 Mapping | LinearReplay | Context digest, u32 source index, original parent, original revision, mapped parent, workspace predecessor, choice-set digest, outcome tag and outcome payload. |

The common choice tail contains the workspace predecessor of the decision's
introduction, the namespace (bytes), the key (bytes) and a u8 selection tag.
Tags 0–3 select Base, Ours, Theirs or Delete, respectively. Tag 4 carries the
complete edited record (bytes), including a zero-length present value.
The predecessor is bound separately from the current workspace checkpoint.
It can be known before storing the choice and avoids a content-address cycle.
The branch names use the core's portable branch syntax, at most 128 bytes,
and the roles are distinct, including any observed onto branch. The replay
range contains 1–4096 distinct source CIDs, excludes the boundary and ends
at the original tip. Graph ancestry requires separate repository verification.

Inputs and Context digests are raw SHA-256 of the complete corresponding
workflow record, including the envelope. The adapter declaration digest is
raw SHA-256 of its own canonical root-committed bytes. Each differs from
the storage BLOB CID over a core object envelope. Plan decoding checks the
Inputs digest and kind and exposes the Context digest. Choice binding also
checks the selected inputs and the expected step and introduction predecessor.
The initial replay step must use the selected onto revision as mapped parent.
The caller still has to prove the actual mapped cursor, retained history,
conflict address and complete choice set.

Integration phase tags are 0 Active with no payload, 1 Finalized with the
workspace predecessor, choice-set digest and model effect, and 2 Cancelled
with the workspace predecessor. Finalized binds the target and incoming
parents in that order through the context. Its model revision must differ
from both parents, including when the resolved tree equals the target tree.

Replay phase tags are 0 Active and 1 Ready with no payload, 2 Published with
the workspace predecessor, publication transaction and retained reference
event identifier, and 3 Cancelled with the workspace predecessor. Ready and
Published require the full selected range. Replay mappings have outcome 0
Applied with a model effect, or 1 Skipped with no payload. A model effect is
the transaction (16 bytes), request digest and resulting model revision, in
that order. The request digest is raw SHA-256 of the canonical core merge
request for Integration and the canonical core draft request for replay.
Applied advances the source index and mapped tip. Skipped advances only the
source index and derives its result from the unchanged mapped parent. The
repository must independently prove an empty resolved delta for Skipped.
The mapping's workspace predecessor refers to the checkpoint before the
step finishes. Each choice retains the predecessor before its introduction.

The choice-set digest is SHA-256 over the domain
`bimv/workflow-choice-set/v1\0`, context digest, kind byte, the same fixed
endpoint fields as Choice, and each complete Choice record's raw SHA-256
digest in strictly ascending namespace/key order. The domain strings use a
literal NUL terminator. Empty sets still bind the exact operation and step.
The initial replay mapping digest is SHA-256 over
`bimv/workflow-mapping-start/v1\0` and the context digest. Each step computes
SHA-256 over `bimv/workflow-mapping-link/v1\0`, the previous mapping digest
and raw SHA-256 of the complete tagged Mapping record. The initial mapped
tip comes from onto. Each mapping transition checks context, phase, selected
source endpoints, mapped cursor and the supplied workspace predecessor. The writer
must verify the retained prefix, complete conflict set, original choice
introductions, request/receipt closure and branch guards independently.

Decoding borrows variable fields under cumulative operation input, metadata,
record and work limits. Encoding admits output and staging before allocation.
Staging covers construction, and callers retaining the encoded bytes must
account for their lifetime. Native authorization, protected publication,
adapter validation and the compatibility cutover are subsequent steps.

#### Native start preparation

`Repository::prepare_workflow_start` binds the exact portable inputs and
context to a healthy native repository handle. It checks the project, exact
local format and creation-time references in one pinned read. Integration
requires explicit DAG capability and uses one bounded all-parent graph walk
to prove the selected base is reachable from both ordered parents. Linear
replay requires explicit reference-event capability. Each selected source
must have its expected single parent, and the selected boundary and onto
revisions must exist. An observed onto branch must match its declared head.
Workspace, archive and candidate creation slots require absence as specified
by their roles. A present empty ref is distinct from absence.

Each selected model root is searched for its reserved declaration through a
bounded, hash-checked tree path. The exact structured declaration must match
the context digest and the repository project. A shared declaration BLOB is
verified once per pinned read. This leaves model payloads outside the path
unread. Integration graph limits and cumulative operation limits govern
the graph, selected replay edges, manifest paths and staging. The proof
borrows the immutable plan bytes and is tied to the original repository
handle. The read-side freshness check repeats format and ref predicates.
A separate guarded genesis call verifies selected model closure before the
writer repeats the live predicates.

#### Guarded native genesis

`Repository::start_workflow` uses the same-handle preparation as a
creation argument. Its fresh path verifies the selected immutable revision
and model closure under a bounded pinned read, then opens a protected native
writer. The writer checks the captured project and complete local format,
direct selected revision objects, and live reference predicates. Integration
creates a workspace. Linear replay also creates candidate at onto and
archive at the original tip in the same transaction. The source and target
model heads stay at their existing revisions.

The workspace begins with one linear revision with an empty parent and
three rows. Their keys are the first 16 bytes of SHA-256 over
`bimv/workflow-workspace-key/v1\0` followed by the ASCII label `context`,
`inputs` or `state`. The values are the exact canonical GBWF records, with
the state derived from the selected context. The request message is
`Start generic workflow`. The revision and receipt use SHA-256 over
`bimv/workflow-guarded-request/v1\0`, the start-purpose byte 0, the kind
byte, the context digest, a big-endian u64 length and the exact canonical
local draft request bytes. The purpose domain distinguishes guarded genesis
from a regular commit containing the same rows.

`Repository::retained_workflow_start` checks the exact receipt and
independently rebuilds the genesis tree and revision identity in a pinned
read. It verifies the bytes of every generated node, value and revision.
It can return the original result after reopening or after later progress.
An unknown transaction returns a miss. Reused transactions and inconsistent
retained bytes fail. A competing completion found after writer acquisition
undergoes the same byte verification. These paths observe historical
results without moving any ref.

#### Guarded native choices

`Repository::save_workflow_choice` verifies the workspace genesis and every
supported choice revision up to the supplied predecessor. A fresh save also
requires an exact same-handle generic merge plan for the active model branch.
The plan checks the complete raw address and refuses automatic or missing
rows. Core and captured adapter limits bound edited bytes. The whole-record
selection remains semantically unvalidated. The writer repeats the exact
workspace, model, source and other applicable branch guards in the same
native transaction that stores the choice.

`Repository::save_workflow_point_choice` uses the same request, writer
and retained receipt. Its fresh admission reads the three exact model
declarations and the selected address in one pinned snapshot. It checks
tree paths, BLOB hashes, complete stored addresses and whole-record
conflict classification. The point check authorizes a workspace choice.
Candidate preparation and model publication still require the complete
checked model and complete choice set.

A choice occupies one row keyed by the first 16 bytes of SHA-256 over
`bimv/workflow-choice-key/v1\0`, context digest, kind byte, the same fixed
step fields as Choice, and the length-framed namespace and key. The bytes
are the canonical GBWF Choice record. The exact address is checked when a
row is replaced, and the three genesis keys are reserved. The revision
message is `Select workflow record ` followed by the lowercase hexadecimal
row key. The guarded request digest uses the genesis domain with
purpose byte 1 and includes the genesis CID after the context digest.
The inner request binds the actual workspace predecessor, exact old value
commitment, new choice bytes and message.

Inspection rebuilds each single-row transition and verifies its result
root, generated objects, receipt and introduction predecessor. Ordinary
draft revisions and revisions that carry extra tree changes fail this
audit. Replacing a choice creates a new revision, and unrelated choices
retain their original introductions. `Repository::retained_workflow_choice`
uses the original predecessor and verifies the exact historical outcome
after reopen or later workspace changes. The raced retained path repeats
the same checks in the writer snapshot. Neither lookup advances a ref.

Genesis and guarded choice updates use the same checked record decisions
for Integration and LinearReplay. Each call audits the requested workspace
prefix under cumulative limits. Replay binds choices to the current
original and mapped endpoints. Reusing verified history across calls
remains subsequent work.

#### Candidates from retained choices

`Repository::prepare_workflow_candidate` binds a selected workspace
checkpoint to its exact same-handle model plan. It checks the retained
choice count against the model's conflict count, then derives the expected
storage key for each conflict. Each lookup verifies the complete raw
address, context and step. Original introductions come from the verified
workspace history. Model records that resolve automatically require no
retained choice. Missing, extra or mismatched choices fail preparation.

The method orders borrowed choice views by raw namespace and key and
computes the existing canonical choice-set digest from the stored bytes.
The model planner consumes the same views under cumulative input, work,
staging and retained-candidate limits. Edited values borrow the pinned
snapshot through selection. The candidate retains the model session's
lease and exposes its exact workspace checkpoint and choice digest for
inspection. A historical checkpoint can still be prepared after the
workspace advances. Preparation keeps model and workspace refs untouched.

An exact empty candidate is representable for linear replay. The guarded
writers below consume the checked candidate. Its result remains
semantically unvalidated. The [explicit CLI route](STRUCTURED-WORKFLOW-CLI.md)
uses these same writers.

#### Atomic native Integration completion

`RecordEditSession::finalize_workflow_integration` accepts the private
candidate from the same owner and requires explicit opt-in to an unvalidated
local result. It audits the exact active checkpoint and the selected
declaration, endpoints and choices. Fresh publication requires complete
verification of the selected merge parents and checks the source, target
and workspace refs again inside the writer. The model revision retains the
ordered target and source parents even when the selected records equal the
target. The model and terminal workspace revisions commit together with
distinct transaction IDs and receipts.

The workspace completion changes only the state row under the message
`Finalize workflow integration`. The writer stamps the actual model CID
into the checked final 32-byte slot of the encoded terminal state. The
workspace request fingerprint uses `bimv/workflow-guarded-request/v1\0`,
purpose byte 2, the Integration kind tag, the context and genesis CIDs, and
the big-endian 64-bit length and bytes of the canonical draft request. The
model keeps the ordinary merge request encoding.

An exact retry checks both receipts before fresh ref and cursor guards. It
replays the prepared model request to verify the exact retained result and
reconstructs the workspace transition. A raced pair receives the same
checks. A lone receipt is refused without repair. Retained results never
rewind the model owner. The workspace inspection path verifies the
predecessor, choice digest, terminal transition, both receipt bindings,
ordered model parents and directly referenced model root. Exact model
reconstruction requires the prepared candidate and its request. These
checks do not establish semantic validity, authorship or shared admission.

#### Native LinearReplay Apply/Skip

`RecordEditSession::advance_workflow_replay` advances one checked step from
the same owner and requires explicit opt-in to an unvalidated local result.
It checks the selected original parent, original revision and mapped
candidate parent. A fresh step verifies their model closures and guards
the workspace, candidate, source, archive and any observed onto ref.
The candidate guard follows the proved mapped tip after each step.

A nonempty resolved delta writes a linear model revision with the mapped
parent as its sole parent. That revision, its receipt and the two-row
workspace transition commit together. An empty resolved delta writes the
workspace transition only and preserves the mapped tip. Its model request
metadata has no durable effect. The original source and archive refs stay
at their captured tips during a fresh step. The last step leaves the
workspace Ready and the candidate on its private branch.

The workspace transition uses `Advance workflow replay` and changes the
`state` row and one previously absent mapping row. The mapping key uses
the existing workspace key derivation with `mapping/` followed by the
four-byte big-endian source index. Its canonical guarded fingerprint uses
the Integration completion domain and purpose byte 2, with the LinearReplay
kind tag. The Applied model retains the ordinary draft request encoding.
Choices remain stored by step, including when consecutive steps have
conflicts at the same raw address.

Inspection walks back to genesis and verifies the transitions in order.
It checks each step's exact predecessor, choices and derived state,
workspace receipt, and the receipt and directly referenced root of any
Applied model. It exposes the next step and its choice count when Active,
and the last step with zero pending choices when Ready. Inspection proves
retained transition consistency. Independently reproducing the selected
model bytes or proving an empty delta requires the checked candidate.
Exact Apply retries replay the retained model request and reconstruct the
workspace transition. Exact Skip retries use an independently prepared
empty candidate and the workspace receipt. Raced receipts are verified
again in a pinned read, incomplete Apply pairs refuse, and retries never
rewind the model owner.

This native path re-audits the selected workspace prefix per call and
verifies full selected model closures for a fresh step. The bounds apply
to that work. Sparse candidate preparation alone does not imply sparse
completion. Final publication is the separate guarded operation below.
The native cancellation operation is documented below. The [structured workflow commands](STRUCTURED-WORKFLOW-CLI.md) use the same guarded library path.

#### Guarded native replay publication

`Repository::publish_workflow_replay` takes an exact Ready checkpoint,
distinct reference-event and workspace transaction IDs, and explicit
acceptance of an unvalidated local result. Fresh publication verifies the
selected original parent chain, declaration and model closures. The
source must still name the original tip, the archive must retain that
tip, the candidate must name the mapped tip, and the workspace must be
at Ready. An observed onto ref must still name the original onto
revision. The writer checks the same refs again. It changes the source
to the mapped tip and retains the reference event and Published
workspace revision in the same transaction.

The reference event uses the existing canonical `GBRE` encoding. Its
operation uses the exact workflow operation bytes. The plan and
ownership checkpoints name the guarded workflow genesis. The mapping
checkpoint names the Ready workspace, and the selected-range
commitment is the complete tagged Inputs digest. The read guards are
ordered by branch name. The source's own expected head is in its
dedicated field. The completion uses the message `Publish workflow
replay`, replaces only the `state` row and binds the Ready predecessor,
event transaction and event CID. Its guarded fingerprint uses purpose
byte 3 and the LinearReplay kind tag. Existing event and workflow
encodings keep their historical meanings.

Exact retry checks both retained rows and reconstructs the Published
transition. A racing pair is verified independently in a pinned read.
Either partial outcome refuses and retained success never changes a
later source head. The Published workspace reader verifies the bound
event. Complete verification starts from retained reference events and
uses the exact genesis revision to select the historical or W-01 audit
on the same pinned snapshot and aggregate limits. The W-01 path verifies
the complete guarded workflow history and selected model bindings. Backup,
restore and offline intake use that verification without executing the
event or requiring the original live refs. This path supplies local
versioning evidence without semantic validation, user attribution or
shared admission.

#### Guarded native workflow cancellation

`Repository::cancel_workflow` accepts an Active Integration or an Active
or Ready LinearReplay. The exact selected workspace head is its only live
ref guard. The writer appends a cancellation to that workspace and
preserves all model refs, prior choices and mappings. An exact historical
retry independently verifies the retained receipt and transition before
requiring a live workspace match. A matching receipt found in the writer
receives the same verification. Both checks preserve any later workspace
head. The original predecessor remains inspectable.

The completion uses the message `Cancel workflow` and replaces only the
`state` row with the exact typed Cancelled state derived from the
predecessor. Its guarded fingerprint uses purpose byte 4 and the original
workflow kind. The transition preserves the replay source index, mapped
tip and mapping digest. The workspace reader reconstructs the exact
request, receipt and result tree. Terminal states are closed to subsequent
workflow transitions. Cancellation retains its local draft attribution and
writes one workspace receipt.

## Licensing boundary

BIMopen Versions-owned contract, suite and opaque implementation use `AGPL-3.0-or-later`, matching the package manifests and the [LICENSE](../LICENSE) file. An adapter can be maintained and licensed separately where the AGPL allows it.

Every actual external adapter, codec, SDK, binding and redistributed asset still needs its own compatibility/notice review. No external codec has been selected or cleared by this proposal. Separate repositories or IPC are not automatic licensing exemptions. Existing third-party notices remain; the project's dual license is not a claim that all current dependencies have that exact license. The source-code license does not relicense imported models, embedded resources or other user/third-party content retained as artifacts.

## Decisions resolved by the user on 2026-10-24

| ID | Question | Accepted decision |
|---|---|---|
| A-01 | What must reconstruct exactly? | Structured adapters preserve exact record addresses and bytes. Only the opaque adapter preserves the whole file byte-for-byte. No second BIMopen container copy. |
| A-02 | What does one declaration cover? | One adapter/model per model revision, declaration in its root; workflow/catalog metadata remains separate. Old core revision bytes stay unchanged. |
| A-03 | How are opaque files stored and conflicts handled initially? | Deterministic fixed-size chunks for storage/binary diff; whole-artifact resolution and no automatic concurrent binary/semantic merge. Representation-only identity and insertion costs stay explicit. |
| A-04 | How do new and old paths coexist? | The generic writer may coexist with explicit legacy readers/handlers. Prepare the verified migration/deprecation plan before deleting routes; preserve historical bytes, signatures, defaults and explicit capability activation. |

The initial Rust surface, bounded canonical declaration bytes and adapter-ID naming are exercised by the conformance prototype under these decisions. Host GUID/schema/batch integration and projection 2 remain future coordinated work, not already available or implemented interfaces. The field-merge capability is a reserved form only; its implementation is explicitly deferred. Any new ambiguity affecting data preservation, identity or history migration must be reported before choosing behavior. This document does not resolve existing C-01–C-04 or D-01–D-10 contracts by implication.
