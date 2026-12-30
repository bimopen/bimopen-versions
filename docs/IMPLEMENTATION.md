<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Implementation status

Updated 2026-12-01. The implementation goal is a stable, reliable, performant collaboration and version-control engine. This document records delivered behavior and remaining work; the initial storage foundation is not completion of the product.

## Current architecture consolidation

New unrelated features are stopped while the [format-independent adapter contract](ADAPTER-CONTRACT.md) is implemented and the existing adapter is consolidated onto it. The user separately authorized the initial local, read-only WebUI; that narrow browser slice is tracked below and does not authorize network collaboration or cross-application interoperability. The architecture decisions are accepted; the initial portable Rust boundary, canonical declaration/record codecs, reusable conformance checks and opaque adapter are implemented. Conformance now exercises declared whole-candidate validation against an independent fixture under shared metadata/work limits; matching `NotValidated` remains unvalidated. The contract separates generic record/history/integration mechanics from all format knowledge. Structured adapters preserve exact addresses and bytes per record; only the opaque adapter reconstructs the original file byte-for-byte. No second BIMopen container copy is planned.

The current work refactors the existing in-repository BIMopen implementation onto that boundary: raw contract views, shared native ownership/leases and an advancing generic record session are implemented. Single-model and atomic model/followup publication services are shared with the legacy BIMopen wrapper, including journal intent/outcome storage. Generic record-plan ownership now reuses those checked snapshots and the shared lifetime pool. Generic whole-record candidates and their ordinary atomic model/completion facade use the same lifetime pool. The W-01 native Integration writer now publishes a typed terminal workflow with its model revision. The native LinearReplay writer advances Apply/Skip through Ready; the generic coordinator and `workflow replay-run` CLI can drive remaining steps, stop at unresolved conflicts with a resumable checkpoint, and leave publication separate. Adjacent steps reuse the live candidate session and previous source snapshot only when exact branch, declaration, revision and source-order guards match; otherwise they use a full merge opening. Native replay publication atomically advances the source and retains its event and Published workspace. Native cancellation closes the workspace independently of model ref movement. The explicit structured CLI uses W-01. Read-only workflow status already routes W-01 and legacy integration/replay checkpoints through their exact typed readers; it does not normalize or rewrite their history. Legacy mutations still use the original profile-specific handlers. Further integration/rebase orchestration must follow the reviewed compatibility plan; existing formats, signatures and receipts are not silently rewritten or deleted. Actual external crate transfers and shared adapter repositories require the user's later go-ahead and host coordination. The broader remaining product requirements below remain in scope.

The supervised editor protocol now also drives the W-01 LinearReplay lifecycle: it selects a bounded source range, records per-step choices, applies or skips checked steps, publishes the Ready result atomically to the configured edit branch, and supports cancellation. Its capability is advertised only for a repository with retained reference-event support. Workspace roles are checked so a replay created for another publication branch cannot be driven through this editor connection. Model changes continue to report `semantically_validated: false`; host integration, workspace rediscovery, and full cross-process lifecycle qualification remain open.

## Implemented foundation

- Rust workspace with independent `bimv-core` and `bimv-bimopen` libraries and the `bimv` CLI, licensed AGPL-3.0-or-later.
- Portable 128-bit identifiers, strict lowercase textual encoding, canonical binary content and SHA-256 identities, known-answer vectors.
- Deterministic immutable model trees with incremental path copying and linear initial bulk construction. Model versions share unchanged content.
- Native packed transactional storage with immutable local revisions, parent history, local branches, and historical point reads.
- Conditional branch updates, whole-changeset atomicity, exact element preconditions, and project-scoped idempotent transaction retries.
- Guarded logical deletion of ordinary LocalDraft branch names is available through `branch-delete` and the opt-in editor `delete_branch` request. Both require an exact-head check, retain all immutable history, and refuse managed namespaces and protected profiles; the editor also protects its configured edit branch. Deletion does not garbage-collect objects or impose a default-branch policy.
- The additive read-only `workflow_summary` gives W-01 and retained legacy integration/replay inspectors a common presentation envelope with explicit schema or adapter-profile tags. It does not replace typed readers or supply preparation/publication evidence.
- `bimopen deliver` materializes one explicitly selected retained native revision and returns an ephemeral receipt marked `local_export_only`. The receipt binds project, revision, export mode, codec, record counts and absent semantic validation; it does not assert authorship, a release base, complete dependencies, approval or produced-document coverage.
- Immediate local database durability; exclusive native repository ownership; directory relocation without absolute-path dependencies.
- [Initial structured record import](EDITOR-STDIO.md#import-the-first-editable-version) accepts a bounded binary stream from the host before the editor takes ownership. It checks the expected project and publishes one editable revision atomically on an empty LocalDraft working branch. An exact logical retry verifies the original receipt after later branch advances. The host supplies the declaration and records. The CLI streaming path stages payloads in a private file and uses an ordered on-disk redb index with a bounded in-memory write batch; temporary-index transactions are non-durable because the index is private scratch that can be discarded if the operation is interrupted. The shared logical staging cap accounts for persistent index rows and keys, the active batch, transient encoded rows during flush, and a decoded row address during visits; admission reserves each row and batch together. `--max-bytes` separately bounds stream and payload bytes. Initial tree construction uses a depth-bounded right spine instead of a model-sized entry vector. These logical bounds do not claim a process-RSS or aggregate physical-scratch limit. See the [measured results and qualification limits](BENCHMARKS.md#disk-backed-staged-import-and-full-replacement-2026-12-01). The resulting local draft carries `semantically_validated: false`.
- The complete-snapshot `StagedRecordSave::replace` path now merges the ordered model walk with the disk index and writes only changed records to a second bounded on-disk delta index. It does not retain a model-sized change map. Exact replay verification compares the ordered model and staged index in one pass rather than doing one disk lookup per record. The latest synthetic release probe took 276.43 seconds for a one-record replacement and 549.35 seconds for exact replay at ten million records; replacement still scans the complete projection, so large full-model saves remain expensive. That probe predates the shared staging-accounting refinement in commit `55f7838` and was not rerun afterward. These observations do not qualify production BIM workloads or other platforms.
- [Supervised editor owner](EDITOR-STDIO.md) over inherited pipes with bounded historical reads and comparisons, incremental structured record batches, and exact receipt lookup across restarts. The Linux CLI suite passed 171 tests, including a deliberately lost commit reply. Native editor integration still needs the host-supplied incremental projection and change feed.
- [Editor edit receipt recovery](EDITOR-STDIO.md#save-and-recover) verifies a retained save in one pinned native read. It checks the declaration at the exact base revision, the affected record preimages, the canonical request and the resulting model root. This is an affected-record proof. A receipt miss still requires complete historical baseline verification under the launch limits. The existing response fields are preserved, and recovery leaves the edit session and prepared batch in place. The [single-record recovery benchmark](BENCHMARKS.md#recover-a-retained-incremental-editor-save-2026-11-14) covers synthetic baselines through ten million records.
- [Editor history pages](EDITOR-STDIO.md#browse-one-immutable-history) expose the checked all-parent revision order of an exact retained tip, including both parents of a merge. Each page reads bounded revision metadata in one native snapshot and remains stable across later branch edits.
- [Record history pages](EDITOR-STDIO.md#trace-changes-to-one-record) show additions, modifications and removals of one exact projected identity along all selected parent edges. The scan reads bounded tree paths, memoizes checked nodes within a page and reads model payloads only when explicitly requested through the separate value API.
- [Background editor comparison](EDITOR-STDIO.md#compare-in-the-background) compares two exact retained revisions in one read-only worker, supports cooperative cancellation and retains one bounded pageable result. The native owner can continue local reads and guarded writes while the comparison is running.
- [Editor revision declaration lookup](EDITOR-STDIO.md#check-adapter-identity-before-comparing-records) reads the checked generic manifest and its canonical identity from one exact revision without scanning model records. The host can check projection compatibility, identity scheme and lineage before matching records for an overlay. The lookup also works for non-incremental generic projections and returns null declaration fields when the generic manifest is absent.
- [Guarded editor overlay comparison](EDITOR-STDIO.md#start-a-guarded-overlay-comparison) starts the existing background comparison job only when both exact revisions carry the requested canonical declaration with exact-record reconstruction and an identity-bearing projection. Hosts use the existing job controls and selected-value reads. The guard checks declared comparability. The host resolves identity reuse and geometry.
- [Editor overlay selection comparison](EDITOR-STDIO.md#compare-an-overlay-selection) applies the same declaration guard and reads up to 256 selected projected IDs at two exact revisions in one pinned native read. The result returns changed BLOB identities in input order. The host supplies the viewport or selection, and the comparison reads neither unrelated records nor selected payloads.
- [Editor record value pages](EDITOR-STDIO.md#read-selected-records-for-an-overlay) fetch selected exact values and BLOB identities in one pinned read per page. A host can load both sides of a change and fetch additional records in the appropriate revision context.
- [Common workflow status](STRUCTURED-WORKFLOW-CLI.md#inspect-an-older-workspace) inspects exact structured and legacy BIMopen integration/replay checkpoints with their original typed readers. Legacy observations retain their native profile, plan and completion domains.
- [Workflow listing](STRUCTURED-WORKFLOW-CLI.md#list-workspaces) recovers W-01 Integration and LinearReplay workspaces after a lost start response, including genesis and the latest checkpoint. The default pages canonical CLI-managed names; `--include-custom` scans bounded pages across all refs and discovers host-named workspaces from their recorded context and exact role match. Both paths audit within one pinned read and are verified read-only against refs and exact database bytes.
- [Structured replay from revisions](STRUCTURED-WORKFLOW-CLI.md#start-a-replay-from-revisions) selects a bounded linear source range and starts the same W-01 workspace as the canonical host-file route. It retains the original source tip and supports exact retries after publication.
- [Structured integration from branch tips](STRUCTURED-WORKFLOW-CLI.md#start-an-integration-from-branch-tips) uses the same merge-base selection and guarded W-01 start as the supervised editor. The CLI accepts exact branch tips and returns the retained workspace for inspection and resolution.
- [Structured workflow preview and conflict pages](STRUCTURED-WORKFLOW-CLI.md#preview-the-current-result) report automatic changes, retained choices and unresolved conflicts. The CLI and editor share one checked affected-record walk. Saving a choice verifies the selected conflict and uses the original guarded workspace writer. Finalization still requires complete model checks.
- [Retained Integration retry](BENCHMARKS.md#retained-structured-integration-retry-2026-11-13) reconstructs the exact request from affected records and verifies the original model and workspace receipts. The CLI and supervised editor use this read path before opening complete models for a fresh merge.
- [Editor branch pages and creation](EDITOR-STDIO.md#list-and-create-branches) list live references by name and fork an ordinary branch at an exact retained revision under an explicit launch permission. The existing edit session and prepared batch remain usable. The standalone `bimv branches` command uses the same native page reader.
- [Editor revert](EDITOR-STDIO.md#revert-a-local-revision) previews and applies whole-record compensation through the existing native draft writer. One checked plan is reusable under the same repository owner and exact selection. Fresh apply checks the branch head and preimages, and exact retries preserve newer edits.
- [Detached editor transfer](EDITOR-STDIO.md#receive-remote-history-during-an-edit) uses a bounded ancestry offer, an independent resumable SSH process, and explicit native intake by the current repository owner. Editor hosts can rediscover complete and partial project downloads from the configured cache and page the retained received references after restart. A Linux loopback run resumed the same manifest after the source advanced. Verified intake preserved the working branch, and the structured editor fixture also preserved its prepared local batch. Cache discovery and native intake verification run synchronously.
- [Editor integration](EDITOR-STDIO.md#integrate-a-revision) exposes the same durable structured workflow as the CLI, with a computed unique merge base, conflict pages, explicit choices, cancellation and guarded two-parent finalization. The editor can select a received revision or pin the exact tip of another local working branch. A fresh local start writes only the workspace, and an exact retry recovers its original genesis after either model branch advances. The owner reuses checked endpoint summaries for one exact model selection while auditing each requested checkpoint. A fresh merge invalidates the old edit baseline, and exact retries preserve newer work.
- [Editor integration workspace discovery](EDITOR-STDIO.md#rediscover-integration-workspaces) pages a bounded range of editor workspace references and audits the histories that target the configured edit branch. Hosts can recover active, finalized and cancelled checkpoints after reconnecting. The cursor advances over filtered references, and discovery leaves model records unread.
- Configurable changeset limits, CLI input byte bound, content hash checks, explicit unattributed-draft receipts, and capability reporting.
- Full structural inspection with disk-backed reusable summaries, dependency-closure and receipt validation, and explicit work budgets.
- Pinned canonical full-history backups, known-checkpoint matching, staged restore into a new repository, and protection against replacing existing destinations.
- Opt-in bounded CPU hashing for independent replacement values, preserving canonical identities, native coordinator writes and explicit serial fallback.
- Explicit reference-event migration, generic rebase CLI scripting, retained cancellation and guarded opaque local rebase writers, with immutable retries and event-preserving transfer/recovery. Native semantic replay and broader graph modes remain separate.
- Portable Ed25519 signing/provider boundaries, signed credential controls, immutable typed actions, exact-context confirmations, and public evidence inspection against caller-pinned trust. See [identity and actions](IDENTITY-AND-ACTIONS.md) for the separate historical, presented-policy, and shared-admission boundaries.

- Explicit atomic upgrade to a persistent public authority journal, preserving existing draft identities; immutable controls/proposals, exact retries, and separate current-policy decisions.
- Transactional remembered-checkpoint guards, independently pinned CLI project identity, bounded atomic batches with one historical policy pass, and full profile-2 journal backup/restore.
- Portable exact opaque-edit preimages, declared read/resource closure, scoped empty-branch commitment, and fixed conformance vectors.
- Atomic signed local realization with stable branch/domain bindings, fixed signed-profile limits, actual read preconditions, strict whole-head/policy comparisons, deduplicated typed resources, normalized descriptors, and revocation-aware exact successful retries.
- Explicit native profile-3 upgrade preserving old revision and signature identities; complete profile-3 inspection, pinned backup, and staged restore. See [signed realization](SIGNED-REALIZATION.md) for its local authority and declared-closure scope.

- Signed proof-mode activation, public new-key possession and separate-device endorsements, atomic enrollment/rotation/recovery controls, known-device requirements for new realizations, and permanent project-wide root/subject/device reservations.
- Explicit native profile-4 migration preserving historical IDs, full fourteen-table verification and pinned backup/restore, with signed activation retained in every domain.
- Separate protected software-key manager with explicit desktop native adapters, sealed project/owner/device records, public pending handles, bounded cancellation/lock management and isolated fake-store qualification. One explicitly authorized disposable Linux native-entry roundtrip has passed; other desktop native-entry runtime, reboot persistence and deployment qualification remain open. See [credential lifecycle](CREDENTIAL-LIFECYCLE.md).

- Independent host-local root confirmation, durable known-policy floors, mandatory authenticated CLI selection, short store guards, bounded offline policy proofs, and exact two-store policy recovery. A protected redo witness detects or repairs older database headers without silently losing a learned floor. See [independent host trust](HOST-TRUST.md) for the account threat boundary.
- Native policy preparation performs actual profile and project-wide reservation checks before a durable host pending intent; aborted preparations publish no policy/cache changes. A borrowed verified-checkpoint API avoids full policy-history copies in the coordinated action path.

No supplied name, email, machine address, or local path is accepted as verified authorship. This layer preserves drafts while the credential and admission systems are being built.

## Explicit multiple-parent local model history

The experimental [local merge DAG](MERGE-DAG.md) adds kind-3 revision codec profile 2 with two through eight ordered parents and a distinct resolved-merge request fingerprint. First-parent destination/preimage semantics remain explicit; additional immutable parent edges retain the alternate histories. Zero-change merges retain both paths without a fake model edit. Existing kind-0/1/2 objects, v1 request encodings, native table rows and prior revision identities are preserved.

Native capability family v5 has a separate marker for each existing base role. Explicit full-verification migration changes only declared format metadata through the guarded writer; later authority/realization/lifecycle upgrades retain the DAG capability. `RepositoryProfile` still reports the base role, while `supports_merge_dag` reports graph capability. Canonical v5 backups retain the base-role tag, and DAG exchange uses separately versioned bundle framing. A linear target refuses DAG intake until explicitly upgraded. Complete verification, archive, intake and recovery follow all parent edges; unchanged legacy archive encodings remain distinct.

Private `VerifiedMergeParents` binds a complete bounded selected revision/model closure observation to the actual repository handle and exact parent list. A guarded merge writer rechecks direct parent/project/profile facts and destination CAS. `commit_merge_pair` publishes a true model merge and linear workspace completion in one transaction. Historical receipt retrieval and independent transition replay bind every parent and preserve later branch heads. Inherited closure evidence is not fresh verification of unread immutable bytes after physical damage, and a public graph report cannot replace the private proof.

The bounded native workflow `workflow::dag` has new workspace/header/decision/candidate domains and profile 3, selected through `bimopen integrate --dag`. Profiles 1 and 2 keep their existing single-parent result behavior and historical bytes. Model ancestry follows all parents, while typed workspace and exchange-catalog histories reject hidden additional parents. Complete baseline validation, native identity/codec, semantic-validation absence and logical pending/work limits remain separate from the model graph change. Native sessions also bind their private opening to the DAG capability: early retained-receipt lookup checks it in the same pinned read, while fresh/racing writes recheck it in the native transaction. General historical receipt inspection remains role-only. CLI DAG history computes a complete bounded topological result before display truncation; it exposes no fake resumable cursor. `revision --dag` displays the full parent envelope explicitly.

The DAG finalize CLI exposes optional `--max-parent-objects`, `--max-parent-bytes` and `--max-parent-seconds` for complete selected-parent verification. They preserve defaults when omitted and change only the corresponding closure-maintenance allowances; object counts are immutable CAS objects, not native rows. The cooperative preparation deadline includes the graph walk, while its independent 30-second graph deadline and all other limits remain unchanged. The flags are rejected outside `--dag finalize` before repository I/O. See [merge DAG limits](MERGE-DAG.md) for defaults and scope. The earlier `b152287` measurement remains evidence of its explicit library overrides, not a measurement of these later CLI options. The subsequent parent-limit CLI update passes 65 CLI tests with no failures or ignores across thirteen test-suite summaries. That focused result does not replace the 833-test complete-workspace checkpoint. No new performance measurement was run for these options.

The DAG implementation checkpoint records 833 passed tests with no failures; the local eight-check matrix passes, including portable tests/lint and cached target compilation/lint. This addition contributes 59 executing cases and one subprocess worker, with capability-retirement and pinned early-receipt race regressions included. The [four-size DAG integration report](benchmarks/dag-integration-2026-10-23.json) matches signed implementation `b152287` and 150 unchanged Rust/Cargo inputs. One serial process per size completes 202 repeated bounded inspections, four full native selected-state payload/count/hash oracles, independent complete-planner/resolved-result equivalence and retained two-parent history checks at 100k, 500k, 1M and 10M synthetic Elements. At 10M, active/resolved inspection median is 15.208/16.284 ms. Explicit migration takes 266.861 seconds; whole fresh finalization, including complete selected-parent proof and atomic model/workspace publication, takes 274.566 seconds. The facade's complete base opening takes 114.015 seconds; a later fresh-handle convenience retry takes 83.704 seconds in the same process. Whole-process peak RSS is 9,646,400 KiB, including construction, complete scans, four materialized states and full planner/result oracles, rather than isolated facade memory. Explicit benchmark-only limits, ordinary OS caches and the short synthetic history do not qualify default-CLI 10M availability, real geometry, cold storage, CPU parallelism or production capacity. Rebase, signed merge intent, shared admission and the full collaboration requirements remain unfinished.

## Portable reference-event framing

The experimental [reference-event codec](REFERENCE-EVENT-CODEC.md) adds canonical portable request/event framing for future controlled publication: maximum 10,258/10,268 bytes, three distinct reference states, ordered required guards and separate request/event hash domains. Binary decoding validates borrowed bounded fields before retaining input-derived strings/vectors. General JSON deserialization is a separate input path and does not provide that allocation bound. Shape validation establishes no ownership, checkpoint closure, native validity, freshness or authority.

At the reference-event framing checkpoint, the focused portable core suite passes 178 cases: the preceding 171 plus seven independent reference-event vector tests. The six local checks for formatting, strict workspace lint, portable lint, portable WebAssembly, Windows GNU strict lint and Android ARM64 compilation also pass; target-runtime qualification remains separate. No native writer, stored `ref_events` table, capability-family-v6 migration or rebase command is delivered by this addition. The 833-test full-workspace checkpoint and 65-test focused CLI qualification above remain separate executed evidence; no new full-workspace total or performance measurement is claimed here.

## Exact session formats and portable rebase data

[Exact session guards](SESSION-FORMAT-GUARDS.md) bind an opaque project-and-complete-format expectation captured before complete baseline validation and rechecked afterward. Ready checks, same-pinned retained lookups and fresh branch/model/pair/merge publication enforce that expectation, including historical retries. A public base role or DAG flag cannot substitute for the captured format. The copyable expectation is neither physical ownership nor model/authority evidence; private session and parent-proof associations remain separate. Existing request, revision and archive encodings are unchanged.

At this exact-format checkpoint, private version-6 markers, exact inventories, capability conversions and binary `ref_events` redo declarations were present behind an operational barrier. All four future families were refused by live profile gates. A coherent protected future-format fixture proved that public status/open quarantined it without changing database or witness bytes. At that checkpoint, those declarations did not deliver a migration, stored-event verifier, archive/intake support or native rebase publication. The later retained-event foundation below added private handlers while preserving that barrier; the subsequent controlled-rebase checkpoint activates the complete local lifecycle.

The portable [typed rebase records](REBASE-DATA-CODEC.md) implement versioned PLAN/STATE/DECISION/MAPPING/PUBLICATION framing, record keys, source-range and mapping commitments, original-delta commitments and a pure exact two-row publication completion template. Plan source count is at most 4,096; decision payload is at most 16 MiB. Bounded binary intake checks borrowed framing and shape before retaining variable input. An Applied mapping cannot reuse its original revision or mapped parent as a new outcome. Native freshness, actual ancestry, complete mapping/decision/model closure, ownership, current guards and atomic publication require separate verification. `LinearSource` is an intermediate record mode; controlled preserve-merges and signed reapplication remain required work.

At the exact-format and typed-record checkpoint, the complete host-workspace suite passes **863 tests, zero failures**, across 60 suite summaries. Eleven top-level cases are intentionally ignored: ten subprocess workers exercised by their parent tests and the separately authorized native-vault test, which was not repeated. The focused portable core/adapter suites pass **187/21 tests**, with no failures or ignores; the core total adds nine independent rebase vector cases to the preceding 178. All eight local checks pass: formatting, strict workspace all-target lint, both portable suites, portable all-target lint, Windows GNU workspace all-target strict lint, Android ARM64 workspace compilation and portable WebAssembly compilation. Target compilation is distinct from target-runtime qualification. Five exact native guard regressions were also rerun after test-only lint cleanup. No hosted CI, performance measurement or native-vault mutation was run for this addition. Existing benchmark artifacts retain their historical source provenance.

## Retained rebase workspace inspection

The native [read-only rebase inspector](REBASE-WORKSPACE-INSPECTION.md) verifies every typed transition from an exact parentless genesis to an Active/Ready checkpoint in one pinned read. New portable request templates fix genesis, decision replacement and Applied/Skipped mapping completions without changing v1 request bytes. A decision changes only its indexed row; a mapping changes exactly the absent indexed mapping and derived STATE. The inspector tracks the current decision's actual introduction predecessor and rejects hidden or transient rows, changed source deltas and substituted contexts.

Applied model correspondence reconstructs the complete actual changed-only request from retained trees, including candidate branch, parent, transaction, result message and exact payloads. An additional no-op predicate or a result with no actual change refuses. Skipped remains typed correspondence, not proof that an opaque native replay is empty or that a reference guard was evaluated. The final mapped tip retains every Applied result, so one complete selected-closure pass over the distinct checkpoint/original-tip/onto/mapped-tip roots verifies all required generic content, including identity-skipped regions. Physical names can be absent or moved after import.

One aggregate typed budget bounds repeated object fetches/bytes, workspace and row visits, delta task work, all visited revision-parent edges, conservative scratch reservations, retained decision bytes and duration. The complete selected-closure pass has separately reported maintenance limits and shares the remaining whole-audit duration. Increasing aggregate decision retention does not widen the 16 MiB per-record ceiling or reject a smaller valid record. Reports are public observations; they establish no native model semantics, human identity, private prepared-step origin, reference ownership, fresh guards or atomic writer history. The public inspector still refuses Published/Cancelled history. At that inspection checkpoint, native start/step/skip/event publication and version-6 activation remained unfinished; the later controlled-engine section records their delivery.

At this inspection checkpoint, the complete host-workspace suite passes **886 tests, zero failures**, across 62 summaries, with the same eleven intentionally ignored top-level cases. This adds seven independent portable request-vector tests, seven aggregate-budget unit tests, seven public native audit regressions and two private missing-unchanged-BLOB regressions to the preceding 863-test checkpoint. Public tests cover a real decision replacement/Applied/Skipped history, received aliases without original names, transient unknown rows, exact original deltas/predecessors, hidden no-op predicates, selected versus excluded merges, exact/one-below aggregate resource caps, zero duration and unchanged canonical backups on refusal. Private tests require final complete closure to catch a missing shared value for both changed and same-root original states. The portable core/adapter suites pass **194/21 cases**, with no failures or ignores, and all eight local format/lint/portable/target checks pass. No hosted CI, native-vault mutation, capacity or performance measurement was run for this slice; historical benchmark artifacts remain unchanged.

## Retained reference-event foundation checkpoint

The [retained-event foundation](RETAINED-REFERENCE-EVENTS.md) adds portable five-purpose request commitments and fixed derived guards without changing canonical inner v1 request bytes. Native typed inspection now shares one pinned read and aggregate budget. A checked workspace is bound to its read/project, issuing budget and actual request mode; legacy correspondence cannot become guarded publication evidence. The private stored-event verifier requires a completed generic-snapshot proof and validates exact event/Ready/Published completion context, historical sources and model deltas, namespace separation and additional Present guard revisions. Its historical all-role support grants no fresh signed/shared publication authority or native semantic validity.

Prepared v6 archive/intake/exchange handlers preserve event rows, all old archive encodings and explicit monotonic capability checks; received events never execute reference movements. Central, early-retained, signed and selected-closure paths reject event/model transaction overlap while preserving legitimate signed model secondary indexes. Transfer wrappers share cumulative typed work and both deadlines across internal passes; sequential memory use is accounted by peak maxima. Public restoration rejects unavailable families immediately after structural header parsing, before payload/staging work. At this foundation checkpoint, **version 6 remained operationally disabled**: no public migration, native rebase writer or publication command was delivered. Lower-level generated fixtures and fixed wire vectors do not qualify a complete public v6 transfer/recovery lifecycle.

At this foundation checkpoint, the complete host workspace passes **917 tests with zero failures**, across 64 summaries; eleven top-level cases remain intentionally ignored (ten subprocess workers exercised by their parent tests and the separately authorized native-vault test, which was not repeated). The preceding inspection checkpoint had 886 cases. The 31 additions comprise five portable guarded-request cases, ten private retained-event cases, three namespace cases, one original-clock budget case, four archive cases, three intake accounting/collision cases, three exchange-budget cases and two exchange capability-framing cases. The portable core/adapter pass **199/21 cases**, with no failures or ignores. All eight local format, strict host/portable lint, portable-suite, Windows GNU strict lint, Android ARM64 and portable WebAssembly checks pass. Compilation is distinct from platform-runtime qualification. The 28-case exchange suite also passes after an equivalent range-pattern lint cleanup. No hosted CI, native-vault mutation, capacity or performance measurement was run for this foundation; historical benchmark artifacts remain unchanged.

## Controlled local rebase and operational event storage

The [controlled local draft rebase engine](CONTROLLED-REBASE.md) activates version-6 event storage through explicit verified DAG-to-event migration with exact protected-floor/profile/project preimages. All four base roles preserve event history through ordinary role upgrades, full verification, archive/restoration and explicit Completed/Prepared recovery. A journal-upgrade inventory check now uses the exact captured native family, preserving the additional event table while still rejecting unknown tables. Status exposes event capability separately from base role and DAG capability.

Private same-handle/full-format preparation verifies selected linear sources and generic model closure. Atomic writers retain Start name ownership/genesis, decisions, normalized changed-only model/mapping pairs, explicit generic Skipped declarations and exact event/Published completion/source movement. Applied historical acknowledgment requires a strict retained history and full selected model closure before the writer rechecks exact immutable identities; a racing retention is retried. Workspace prediction retains only nodes and compares borrowed payloads. BLOB identities now stream unchanged header/value bytes without a payload-sized temporary allocation. Typed counters and the original clock cover preparation helpers and actual budgeted native writes; bulk-build buffers are explicitly reserved. Immutable generic evidence does not establish native semantic validity, verified human attribution or shared admission.

At the controlled-engine checkpoint, the CLI adds explicit `storage enable-ref-events` after DAG selection, and nine `--max-rebase-*` maintenance flags shared by verification, transfer and recovery. Generic/typed deadlines remain separately configurable and share the operation start. Exchange profile 3 preserves and forwards events with exact header/payload parity and no incoming reference execution. At that checkpoint the source interval remains the intermediate LinearSource mode, and the native cancellation writer and generic rebase CLI were still absent. The next extension below delivers those two surfaces; preserve-merges, native adapter replay, intentional empty commits, signed reapplication and the complete native editor flow remain unfinished requirements. No new capacity, latency or CPU-parallel improvement is claimed for this addition.

At the controlled-engine checkpoint, the complete host workspace passes **965 tests with zero failures**, across 69 summaries. Twelve top-level cases are intentionally ignored: eleven subprocess workers invoked by their parent fault tests and the native-vault test, which was not repeated. This adds 48 executing cases to the preceding 917-test foundation: thirteen private writer/budget/recovery cases, twenty-eight public native workflow/lifecycle/namespace/publication cases, two positive event-exchange cases and five CLI argument/command cases. Executed scenarios include a 4,000-row empty-parent build with same-transaction retry after scratch refusal, all four base roles, eight exact prior/proposed migration images, two distinct events sharing all resource allowances, source-deleted restoration, both cross-replica namespace directions and immutable later-head retries. Private cases reject a floor-coherent forged Applied tree and a missing untouched value; publication process exits exercise Prepared, native-committed and Completed boundaries. The portable core/adapter suites pass **199/21 cases**, with no failures or ignores. All eight local format, strict host/portable lint, portable-suite, Windows GNU strict lint, Android ARM64 and portable WebAssembly checks pass. The six public native-step cases also pass after an equivalent conditional lint cleanup; the 30-case exchange suite passes. Target compilation is separate from runtime qualification. No hosted CI, new credential-store mutation, large-model rebase benchmark or performance measurement was run; historical benchmark artifacts remain unchanged.

## Generic rebase CLI and retained cancellation

The [controlled rebase guide](CONTROLLED-REBASE.md) now documents `rebase start/status/decision/apply/skip/publish/cancel`. Inputs retain explicit transaction identities, genesis and pre-operation checkpoints; each operation cold-verifies its selected history and complete generic closure. Strict bounded plan/model JSON and canonical decision/publication binary are decoded before repository opening. Known nonregular/symlink inputs refuse before opening; exact opened size and end checks precede mutation. CLI output distinguishes generic record history from native validity, human attribution and shared admission. At that CLI checkpoint, capabilities include all four event-enabled native families while native replay, preserve-merges, signed reapplication and CPU parallelism remain unfinished. The next extension adds opt-in independent-value hashing; native replay and parallel graph/audit work remain separate requirements.

Cancellation appends exactly one STATE replacement from Active/Ready to terminal Cancelled under the new purpose value 6; all earlier purpose/request encodings remain unchanged. The only fresh mutable predicate is the workspace predecessor. Independently advanced source/candidate/archive/onto references remain untouched, retaining their newer work as well as the immutable original/mapped paths. Exact retries validate the retained outcome and preserve later workspace heads. The strict guarded audit recognizes cancellation before deriving indexed keys, including a Ready state at the 4,096-source ceiling, and rejects all later transitions. Legacy correspondence inspection does not reinterpret it; Published operations require a subsequent correction rather than cancellation.

The complete host workspace passes **980 tests with zero failures**, across 72 summaries. Twelve top-level cases remain intentionally ignored: eleven subprocess workers exercised by their parent fault tests and the separately authorized native-vault mutation test, which was not repeated. The 15 additions over the 965-test controlled-engine checkpoint are six native cancellation tests, four independent portable cancellation vector/boundary tests and five real subprocess CLI workflows. Cases cover Active/Ready cancellation with independently advanced model references, exact later-head retries, stale workspace and writer-value rollback, ordinary-purpose impersonation refusal, source-deleted restoration, a complete two-source Applied/Skipped publication and all four malformed/trailing/oversized input families before repository opening. The portable core/adapter suites pass **203/21 cases**, with no failures or ignores. All eight local format, strict host/portable lint, portable-suite, Windows GNU strict lint, Android ARM64 and portable WebAssembly checks pass. Target compilation is separate from runtime qualification. No hosted CI, credential-store mutation, new benchmark or performance measurement was run; historical benchmark files remain unchanged.

## Bounded independent-value CPU hashing

The native model writer now supports opt-in [bounded local CPU execution](PARALLEL-EXECUTION.md). It hashes independent BLOB replacement values using scoped workers while collision checks, tree/cache updates, logging, transactions and durability stay on the coordinator. Canonical requests and content identities are unchanged. Default/reopened/recovered handles remain serial; a caller selects between one and 32 participants or an automatic choice captured once and capped at eight. CLI `--hash-workers` selects the policy for ordinary commit, BIMopen import and generic rebase Apply. Small batches retain the existing serial path.

Groups contain at most 4,096 selected changes and require at least two present values and 1 MiB of replacement bytes by default. Workers borrow immutable payloads and return private byte-bound digest evidence; the owner checks association before writing. All started workers join before results are consumed. Failed spawns recompute their chunks serially; a panic returns a structured failure before publication. Guarded rebase precharges up to 1,064,960 logical metadata bytes per batch and checks its original deadline before/after hashing; thread stacks/runtime/native caches and RSS are separate. Diagnostic CPU observations identify scheduling/fallbacks and cannot prove simultaneous overlap, speedup, validity or authority. Retained retries bypass scheduling.

At the independent-value hashing implementation checkpoint, the complete host workspace passes **996 tests with zero failures**, across 75 summaries. Twelve top-level cases remain intentionally ignored: eleven subprocess workers exercised by their parent fault tests and the native-vault mutation test, which was not repeated. The 16 additions over the 980-test CLI/cancellation checkpoint are nine isolated hashing/configuration/worker-failure tests, four public native serial/parallel equivalence and rollback tests, one guarded Applied scratch/identity test and two real CLI subprocess tests. The portable core/adapter suites pass **212/21 cases**, with no failures or ignores. All eight local formatting, strict host/portable lint, portable-suite, Windows GNU strict lint, Android ARM64 and portable WebAssembly checks pass. A retained-retry test uses its own complete-audit allowance after separately proving fresh serial success and parallel-metadata refusal at the same smaller cap. Target compilation remains separate from target-runtime qualification. No hosted CI, credential-store mutation or performance result is claimed by this implementation checkpoint; the frozen harness and subsequent measurements are separate evidence.

The [frozen-source protected-write measurement](benchmarks/parallel-writes-2026-10-24.json) matches signed implementation `5ad9449cd4fe093cd85e5a551de85a520d4cdc32` and 187 unchanged Rust/Cargo inputs. All 16 separate release processes pass uncached exact-transition, retained-retry and complete ordered payload/count/hash checks at 100k/500k/1M/10M sixteen-byte records and two one-GiB payload datasets. Serial/four-participant protected commits at 10M take 143.432/145.315 seconds, with 20,000,001 immutable objects and identical canonical results. The one-GiB serial/four-participant observations are 20.957/17.478 seconds for 1,024 one-MiB values and 22.004/19.166 seconds for 16,384 64-KiB values; automatic selection uses eight participants and takes 16.961 seconds for the one-MiB-value case. The automatic 100k tiny-value case retains serial fallback. All actual participant/fallback counters and samples appear in [benchmark results](BENCHMARKS.md). Whole-process RSS includes fixture/request construction, commit/cache state, uncached replay and full oracle, rather than isolated worker memory; the 10M pair peaks at 7,750,236/7,750,424 KiB. One raw observation per configuration and ordinary OS caches do not establish percentiles, sustained throughput, native geometry/model capacity or other-platform runtime. No source/default-policy change follows from this report; broader product requirements remain unfinished.

## Recognized native-reference inspection

The experimental [reference inspector](NATIVE-REFERENCES.md) adds portable named-MessagePack navigation, versioned recognized-reference rules, full snapshot/pinned-revision audits and `bimopen references`. It retains exact local-u64 source/target IDs, declared schema routes and expected kind sets, reports missing/unexpected targets separately and exposes direct incoming occurrences. The database version-2 marker and inner document-header version 1 remain distinct. Unsupported future header profiles produce no guessed header edges. Annotation owner checks distinguish physical Level references from the supported drafting/section owners of TextNote/Dimension.

One parser ledger covers all framing/navigation, including repeated reads, under node/byte/work/depth limits. Owned graph/kind/key/diagnostic copies are charged before allocation under separate element/edge/staging/sample caps. The native path uses one complete pinned traversal without materializing all native payloads. Raw snapshot validation, core caches, allocator slack, graph ordering and RSS are separate scopes. Counts/full recognized edges are retained even with zero display/diagnostic samples; incomplete unsupported samples can differ by source traversal order. Reports remain explicitly incomplete and are never accepted by writers as semantic/dependency certificates. Existing native archive, structural integration and rebase encodings/behavior are preserved. At that initial inspector checkpoint, qualified resource/reference closure, maintained incremental reverse indexes, edit-impact/gating, geometry and editor workflows remained unfinished. The later indexed-native-batch section below delivers the recognized index subset; full semantics and integration/editor adoption remain open.

At this recognized-reference checkpoint, the full host workspace passes **1,056 tests with zero failures**, across 80 summaries. Twelve top-level cases remain intentionally ignored: eleven parent-invoked crash/fault workers and the native-vault mutation test, which was not repeated. The 29 additions are seven borrowed-parser tests, ten portable/native audit tests, eight independently encoded catalog-vector cases and four real CLI subprocess scenarios. Coverage includes nested enum/collection/header paths, exact high-u64 references, annotation owner classes, ordinary-integer exclusion, future-header no-inference, malformed/duplicate recognized fields, cumulative exact/one-below work and staging bounds, zero-sample totals, pinned/native-snapshot graph agreement and unchanged source/backup/witness observations. Portable core/adapter suites pass **212/50 cases** with no failures or ignores. All eight local format, strict host/portable lint, portable-suite, Windows GNU strict all-target lint, Android ARM64 and portable WebAssembly checks pass. Two retained real copies additionally yield 291/298 recognized references with zero missing/unexpected targets under this profile; file hashes and repository witnesses remain unchanged, with incomplete coverage explicitly retained. These are not complete model, large-scale, latency or target-runtime results. No hosted jobs, native-vault mutation or new benchmark run occurred; historical benchmark content is unchanged.

At the separate reference-scale harness checkpoint, the complete host workspace passes **1,057 tests with zero failures**, across 81 summaries. Twelve top-level cases remain intentionally ignored under the same parent-worker/native-vault policy; the native-vault mutation was not repeated. One new portable independently encoded twelve-node vector checks all 23 ordered occurrences, every reverse-reference ID, fixed graph hashes, exact snapshot commitment and staging totals. Portable core/adapter suites pass **212/51 cases**, across 30/18 summaries, with no failures or ignores. All eight local format, strict host/portable lint, portable-suite, Windows GNU strict all-target lint, Android ARM64 and portable WebAssembly checks pass. Compilation does not establish target-runtime qualification; no hosted jobs or source-project writes occurred.

The [frozen-source recognized-reference measurement](benchmarks/native-references-2026-10-24.json) matches signed implementation `92533eaba05a61cbd9dbcbadcdae8938482f6b9a` and 201 Rust/Cargo inputs. All four serial release processes complete at 100k/500k/1M/10M saved objects, with complete expected-node, occurrence, reverse-ID and raw-payload checks at every size, independently regenerated afterward in Python. The 10M fixture has 24,999,993 recognized occurrences; portable/new-handle/same-handle full audits take 43.753/133.246/135.470 seconds. Whole native-process RSS peaks at 10,065,188 KiB across setup, import/retry, graph construction and native full oracles, excluding the later Python process. Limits are explicitly raised per case; all unmodified-default probes refuse with `MessagePack navigation work` and return no partial successful graph. The separately sampled 101 mixed-target reused-graph lookups plus bounded JSON reports are not full-audit percentiles. Full timings, logical graph charges, quotas and sample boundaries appear in [benchmark results](BENCHMARKS.md). These minimal reference-shaped envelopes do not qualify editor-loadable buildings, geometry, complete reference/identity/resource semantics, a maintained incremental index, long history or production capacity. Default policies and existing library behavior are unchanged.

## Clean native-record rebase

The experimental [native-record rebase facade](NATIVE-REBASE.md) and `bimopen rebase inspect/decide/apply` connect clean native codec-2 records to the existing guarded LinearSource engine. Each step compares original-parent/mapped-parent/original directly, so later mapped lineages do not need the ordinary integration common-ancestor predicate. Versioned canonical whole-record choices bind the exact native plan, guarded genesis and core context, including the actual retained decision introduction predecessor. Partial choices can be persisted and inspected; candidate construction separately requires complete valid resolutions. Unknown generic decision payloads do not become native evidence.

The changed-only path preserves existing integration request bytes. A nonempty candidate and its mapping publish atomically; a proven empty native overlay records a genuine Skip with no unchanged manifest model revision. Private prechecked endpoint evidence advances the reusable original baseline only after acknowledgement. Older checkpoint retries fully reopen their exact historical native baseline under the shared pending ledger and never rewind a newer cursor. Core prepared tokens retained by the facade, previews, candidates and choice buffers hold native outstanding-work leases; core per-call verification also retains its own bounds. Full selected generic closure checks remain, and separate CLI invocations repeat native baseline opening. This adds no large-model replay measurement or latency claim.

All endpoints must be clean Saved states, including unchanged journal/header rows. Whole-record metadata/resources, unknown supported payload bytes, empty/absent distinction, local-ID placement changes and aggregate native bounds are checked. Results remain explicitly `semantically_validated: false`; reference/geometry correctness, permanent identity, preserve-merges, signed reapplication and editor integration remain unfinished.

At this native-record replay checkpoint, the complete host workspace passes **1,027 tests with zero failures**, across 77 summaries. Twelve top-level cases remain intentionally ignored: eleven subprocess workers exercised by their parent fault tests and the native-vault mutation test, which was not repeated. The 31 additions over the 996-test hashing checkpoint are five private candidate/evidence/ledger tests, six independent portable decision-codec tests, two bounded CLI parser tests, five real CLI subprocess workflows and thirteen public native-rebase tests. Full-snapshot planner/result and native-file round-trip oracles cover two successive originals with genuinely divergent mapped ancestry, all whole-record choices, exact unknown bytes and E/T/V placement. Other cases cover partial durable choices, real skips, forged canonical decisions, exact facade/profile association, aggregate pending/core-pair caps, same-transaction retries after refusal and historical receipts after later heads/cancellation. Portable core/adapter suites pass **212/27 cases** with no failures or ignores. All eight local format, strict host/portable lint, portable-suite, Windows GNU strict all-target lint, Android ARM64 and portable WebAssembly checks pass. Cross-compilation is separate from runtime qualification. No hosted CI, new credential-store mutation or performance measurement was run; historical benchmark files remain unchanged.

## Edited native solutions and recognized consequences

The experimental [edited-resolution workflows](EDITED-RESOLUTIONS.md) add owned whole-record alternatives without changing existing `ResolutionChoice`, profiles 1–3 or native `GBNR` profile-1 bytes. The logical whole-record classifier stays profile 2. Integration workspace profile 4 records exact edited values in dedicated typed history and atomically publishes a real multiple-parent result; native rebase adapter 2 uses variable `GBNR` decision profile 2 and context domain version 2. The context binds the actual historical decision introduction, not a substituted later checkpoint.

Edited values retain the exact local numeric ID across Element/Type/View placements, or the exact namespace/key for other records. Empty resources remain distinct from deletion. Partial decisions are durable and replaceable; complete publication separately validates all logical choices, envelopes, mandatory metadata, clean state and aggregate native quotas. Owned copies, metadata, canonical buffers and outstanding prepared operations have separate explicit allowances. Edited replay equal to the mapped parent's bytes uses private Empty evidence and a genuine core Skip. Exact historical retries and source-deleted restoration retain original edited bytes without rewinding a live baseline. No human identity or semantic certificate is inferred.

CLI inspection summarizes edited key, byte count and content hash without printing raw replacements. Integration `--edited` and native replay `--adapter-profile 2` also expose read-only `impact` commands. Complete immutable endpoints are rederived and logical conflict keys/kinds/all alternatives must match before diagnostic choice remapping. Portable impact audits share one aggregate parser node/byte/work allowance, retain graphs sequentially and separately bound targets, samples, logical report entries and streamed JSON bytes. Findings expose effects on unchanged incoming sources after target deletion or kind changes. They retain incomplete-reference and semantic-validation flags as false and never enter private publication proof. These explicit full scans do not deliver maintained incremental indexes, editor latency, complete model semantics or shared collaboration.

At this edited-resolution checkpoint, the complete host workspace passes **1,098 tests with zero failures**, across 86 summaries. Twelve top-level cases remain intentionally ignored: eleven subprocess workers exercised by parent fault tests and the separately authorized native-vault mutation test, which was not repeated. The 41 additions over the 1,057-test reference checkpoint comprise six portable decision-codec cases, two private candidate/ledger cases, eight independent whole-record resolution vectors, six bounded impact cases, five native integration workflows, six native rebase workflows, six real CLI subprocess workflows and two bounded CLI parser cases. Independent full-snapshot and native-export oracles check exact edited bytes, placement and identity limits, partial/replaced decisions, genuine Skip, historical retries, stale/quota refusal and source-deleted restoration. Impact tests check unchanged incoming consequences, aggregate parser limits, sampling and encoded-output bounds without a publication certificate. Portable core/adapter suites pass **212/71 cases**, with no failures or ignores. All eight local format, strict host/portable lint, portable-suite, Windows GNU strict all-target lint, Android ARM64 and portable WebAssembly checks pass against the same 212 frozen Rust/Cargo inputs. Cross-compilation is separate from runtime qualification. No hosted CI, new credential-store mutation or performance measurement was run; historical benchmark files remain unchanged.

## Incremental recognized-reference maintenance

Opt-in [indexed native-rebase facades](NATIVE-REBASE.md#indexed-mapped-candidate-sessions) additionally separate the original source cursor from a maintained mapped-candidate index for both native decision profiles. They stage actual resolved raw changes before guarded completion, share the source pending ledger, advance only the original cursor on a genuine Skip, and preserve newer mapped roots on historical retries. Opening still fully validates both endpoints. This does not implement ordinary integration index adoption, qualified semantics, preserve-merges, signed reapplication or editor consumption. Qualification of this addition is recorded separately from earlier aggregate totals.

The experimental [indexed native facade](INCREMENTAL-REFERENCE-INDEX.md) owns a checked native session and a diagnostic recognized-reference index. Opening now stages the index during one complete pinned native-validation traversal of the same immutable revision. Native validation and recognized-reference parsing retain separate work; both native-limit families are intersected. Initial bounded staging and a one-time reverse-edge sort produce balanced immutable roots in linear construction time from ordered rows. Later updates parse declared replacements and copy only changed tree paths, source occurrences and affected incoming neighborhoods. Unchanged target presence/kind avoids a fanout scan; changed target presence/kind updates problems in unchanged incoming sources.

Private staging follows complete native preimage/placement/envelope/request admission, reserves shared outstanding work and finishes all index construction before a model write. Fresh acknowledgement swaps the prepared roots/cursor; rejected writes do not publish roots, and unhealthy storage retires normal access. Historical exact retries verify retained native transitions without rewinding either index or cursor. There is no public root clone, mutable inner escape, imported index proof or implicit comparison/rebase/editor adoption. Recognized diagnostics remain incomplete and semantically unvalidated.

Exact direct incoming counts use subtree ranks; only requested samples are copied. Explicit full traversals remain available, while global issue totals update incrementally without maintaining a resampled full issue list. Separate bounds cover parser work, affected-edge visits, cumulative opening/update allocations, retained index storage and shared pending operations. Logical counters exclude allocator/Arc overhead, spare capacity, repository caches and RSS; outstanding preparations can share bounded historical roots. Existing complete audits and integration/replay impact commands still scan full selected inputs. At this initial implementation checkpoint, no new scale or latency measurement was claimed for this index. The later measured checkpoint below records the executed scale workload.

At this incremental-index checkpoint, the complete host workspace passes **1,120 tests with zero failures**, across 87 summaries. Twelve top-level cases retain the existing parent-worker/native-vault exclusions; the separately authorized vault mutation was not repeated. The 22 additions over the 1,098-test edited-resolution checkpoint comprise five private persistent-tree tests, five portable index tests and twelve public native indexed-session tests. Independent ordered-map and complete raw/native-reference oracles cover balancing/path copies, exact occurrence counts, high-u64 IDs, placement, kind/deletion effects, unsupported retirement and exact/one-below parser, output, retained-storage and update-work limits. A graph with 10,000 added source objects and 20,009 recognized occurrences accepts one outgoing-record edit with one parsed replacement, at most eight edge visits and fewer than 512 copied tree nodes; these asserted work bounds are not latency measurements or a hot-target-kind-change capacity result. Another test compares 160 deterministic mixed acknowledged batches with complete raw/reference oracles. Historical retries, stale/foreign operations, shared leases, dirty-state refusal, native-cap intersection, format retirement and missing-witness refusal are checked. Witness loss after preparation leaves physical database bytes and the cached cursor unchanged and retires normal access; this is not injected uncertain-write or physical power-loss qualification.

All nine local qualification checks pass against the same **217 frozen Rust/Cargo inputs**: complete host tests, formatting, strict host/portable lint, portable core/adapter tests (**212/81 cases**, zero failures/ignores), Windows GNU strict all-target lint, Android ARM64 workspace compilation and portable core/adapter WebAssembly compilation. Cross-compilation remains distinct from target-runtime qualification. No hosted CI, new credential-store mutation or performance measurement was run. All historical benchmark files remain unchanged. Large-scale index opening/update latency, memory, long-lived history cleanup, comparison/rebase adoption and editor integration require further qualification.

The `native_reference_index_scale` qualification example now exercises six cumulative synthetic states with full streaming index/native-row oracles, actual hot-target same-kind/kind/deletion operations, explicit limits, separate opening/preview/preparation/commit timings, a prewrite affected-work refusal and a historical retry after later acknowledgements. Its small twelve-object smoke run checks all six states and all 39 stages. Large-scale measurements had not yet executed at that workload-addition checkpoint; the previous full-scale reference-inspector reports do not measure the maintained index.

At this index-qualification workload checkpoint, all nine local checks pass against **220 frozen Rust/Cargo inputs**. The complete workspace remains **1,120 passed, zero failed and twelve intentionally ignored**, across 87 summaries; this example adds no test cases. Portable core/adapter suites pass **212/81 cases**, without failures or ignores. Formatting, strict host/portable lint, Windows GNU all-target strict lint, Android ARM64 workspace compilation and portable core/adapter WebAssembly compilation pass. A separate independent miniature audit verifies the six complete states, all five exact request/revision frames and limits, and rejects at least sixteen deliberately altered reports. These local results are separate from device/runtime, full-scale and production qualification. No hosted CI or credential-store mutation was executed for this workload addition; all historical benchmark content remains unchanged.

### Maintained-index scale qualification

The [maintained-index report](benchmarks/native-reference-index-2026-10-24.json) matches signed implementation `fa3a25aaaf801841408706fdcf570fb2e0367610` and **220 unchanged Rust/Cargo inputs**. All four serial release cases at 100k, 500k, 1M and 10M synthetic saved objects complete six full native-row/index/reverse checks and separate independent expected-content verification. A final publication audit rechecks the signed source, executable, three frozen drivers, every raw artifact and independently regenerated results before writing the report. Historical benchmark files and their measured scopes remain unchanged.

The named two-pass indexed opening takes 1.768, 9.592, 20.025 and 368.167 seconds respectively. At 10M, the same-kind raw edit, outgoing-host edit and same-kind placement preparation take 1.387, 1.030 and 0.878 ms; their protected commits take 23.156, 28.845 and 31.070 ms separately. Target-kind change and deletion each perform 9,999,996 edge visits, including old/new neighborhoods, with preparation taking 3.147/3.096 seconds and protected commit taking 25.761/26.764 ms. These are single observations; commit-only times exclude preparation, preview and the complete oracles. Exact counters, configured bounds, all 39 phase timings per case and the historical retry/refusal checks remain in [benchmark results](BENCHMARKS.md).

The 10M whole native process peaks at **14,836,532 KiB RSS**, including fixture/import, native caches, sequential probe/main openings, staged roots, retained retry reservations and full streaming oracles. The later Python process is excluded. This does not isolate index memory or steady-state editing. Raised limits are explicit; unmodified defaults refuse every tested size. Ordinary caches, synthetic reference envelopes and this short six-state path do not qualify geometry, editor latency, long-history maintenance, platform durability or production capacity. At that measurement checkpoint, recognized coverage and semantic validation remained false, and comparison/rebase index adoption, complete dependency/identity rules and editor integration remained unfinished. That report does not measure the later adoption path. No hosted CI or credential-store mutation was run.

### Single-traversal indexed opening

A private observed native-session constructor now feeds the bounded index builder from the existing complete pinned native walk. Initialization and the first index observation failure remain provisional; later index work stops while native validation finishes. Native format/version/manifest/envelope/count failures, captured storage capabilities, configured writer limits and clean Saved refusal retain priority over deferred index errors. Successful index construction uses only the completed private project/revision evidence, followed by a final health/capability check before either owner is returned. Existing public constructors, canonical/native bytes, guarded writes, historical-baseline support and unindexed dirty-archive behavior remain unchanged.

The saved-ID validator set, temporary ordered index maps, reference parsing, edge sorting and immutable tree construction remain part of initial opening. This removes a duplicate complete core traversal; it does not remove either validator or establish constant-memory opening. The named `fa3a25aaaf801841408706fdcf570fb2e0367610` scale report above remains evidence for the preceding two-pass implementation. At that implementation checkpoint, latency and RSS for the single-traversal refactor still required separate measurement.

At this single-traversal checkpoint, all nine local qualification checks pass against the same **222 frozen Rust/Cargo inputs**. The complete host workspace passes **1,138 tests with zero failures**, across 88 summaries; the existing twelve parent-worker/native-vault exclusions remain, and the authorized vault mutation was not repeated. The 18 additions comprise ten private opening tests and eight public native-index opening tests. They cover native-versus-index error precedence, stopping failed provisional builders, clean-state policy, capture/midwalk/post-construction capability changes, witness loss, historical source/root/depth/count evidence, effective quotas, full raw/reference oracles and unchanged storage after refusals. A test-only per-thread counter confirms one actual core traversal for both indexed and ordinary opening; it is not a physical disk-read count or a numerical speedup result.

Portable core/adapter suites pass **212/81 cases**, with no failures or ignores. Formatting, strict host/portable lint, Windows GNU all-target strict lint, Android ARM64 workspace compilation and portable core/adapter WebAssembly compilation pass; cross-compilation is separate from runtime qualification. The final scale example's twelve-object run completes all six states and 39 phases, and the independent miniature verifier rejects nineteen altered reports. Its opening-method description now matches the one-traversal implementation. All earlier measured artifacts remain unchanged. No hosted CI, credential-store mutation or new large-scale measurement was executed at that implementation checkpoint. The later measured checkpoint below supplies separate latency and whole-process RSS evidence.

### Single-traversal scale qualification

The [single-traversal report](benchmarks/native-reference-index-one-pass-2026-10-24.json) binds signed implementation `668f0b7485c581f9ccff1d5b71091e1a4fd9c364`, **222 unchanged Rust/Cargo inputs**, a separate executable and frozen measurement/verifier identities. All four serial cases at 100k, 500k, 1M and 10M complete all six native/index/reverse states, five real writes, refusal probes and retained retry. Independent regeneration agrees with every required state and request/revision frame; all six revision/root pairs equal the preceding maintained-index workload. Final publication repeats independent regeneration and verifies source, executable and raw artifacts. Twenty miniature report-tamper probes were rejected before measurement.

At 10M, main complete indexed opening takes **247.750 seconds**. Ordinary preparation takes **1.048–1.420 ms**, with protected commits separately at **25.162–26.767 ms**. Actual kind change/deletion preparation takes **3.179/3.262 seconds**, with **9,999,996** edge visits each. Whole native-process peak RSS is **14,836,348 KiB**, including fixture/import, caches, separate probe/main openings, held roots/reservations and complete native oracles; the Python audit is excluded. These single synthetic observations use raised caps and ordinary OS caches. They do not establish steady-state editor memory, geometry, complete dependencies, long-history replay, platform durability or production capacity. Later adoption/replay APIs have separate qualification boundaries. All earlier benchmark artifacts remain unchanged.

### Explicit indexed comparison and adoption

The indexed native owner now prepares a complete clean Saved native comparison plus a privately staged reference-index transition. All raw namespaces and placement events feed the final overlay independently of display samples. Separate native/index leases precharge full work allowances in the existing pending ledger; rejected preparation exposes no partial owner. Adoption checks both private associations, the exact baseline/evidence, an unconsumed patch, storage capabilities and the observed selected head before advancing either cursor. Success consumes the patch even for a same-revision target; a same-root newer revision advances the exact source with zero raw events. No model/branch write, durable consumer receipt, ancestry inference, automatic following or semantic proof is added.

A new `IndexedComparisonLimits` default partitions native staging to 32 MiB while preserving the existing 64 MiB index-update and 128 MiB pending defaults. Held preparations remain charged until dropped, including successful ones. A private native commit guard now runs only after exact retained-transaction lookup and transition verification, before any fresh writer call. This preserves an old successful batch's receipt after explicit adoption back to its original base while still requiring a staged patch for every fresh indexed ACK. Canonical encodings and existing unindexed comparison defaults remain unchanged. The earlier scale reports retain their named implementations; this adoption path has no new performance qualification.

At this indexed-comparison checkpoint, all nine local qualification checks pass against the same **224 frozen Rust/Cargo inputs**. The complete host workspace passes **1,157 tests with zero failures**, across 89 summaries; the existing twelve parent-worker/native-vault exclusions remain. The 19 additions comprise nine private association/lease/fresh-guard tests and ten public indexed-adoption tests. Full raw/reference oracles cover independent-session catch-up, nine complete events across all clean namespaces with zero display samples, placement and present-empty data, same-revision consumption, same-root new-revision source advance, stale/foreign targets, malformed and dirty refusal, exact affected-work/pending caps, lease release and storage retirement. A genuine guarded reference publication back to a batch's original base verifies that its retained receipt still replays without rewinding index, cursor or head. Old uncommitted work retains its existing guarded refusal.

Portable core/adapter suites pass **212/81 cases**, with no failures or ignores. Formatting, strict host/portable lint, Windows GNU all-target strict lint, Android ARM64 workspace compilation and portable core/adapter WebAssembly compilation pass. Cross-compilation is separate from runtime qualification. Existing benchmark artifacts and their scopes remain unchanged; no new comparison/adoption timing, RSS, geometry, editor, network or production qualification is implied. No hosted CI or credential-store mutation was executed.

### Indexed mapped-candidate rebase

Both native decision profiles now offer an opt-in [indexed rebase facade](NATIVE-REBASE.md#indexed-mapped-candidate-sessions). The original-source cursor remains separate from the mapped candidate index. Opening fully validates both endpoints; a private observer stages exact resolved raw replacements/deletions before atomic Apply/Skip. Staging shares the original native pending ledger. Profile-1 completion now charges retained core state as profile 2 already did. Applied installs prebuilt roots bound to the model receipt; Skip preserves the mapped source. A reopened predecessor recognizes a retained step once, while older retries preserve newer roots/cursors.

All **nine local checks pass against 226 frozen Rust/Cargo inputs**. The complete host workspace passes **1,173 tests, zero failures**, across **90 summaries**, with the existing twelve parent-worker/native-vault exclusions. The **16 additions** comprise four private ownership/ledger/refusal tests, three private candidate-observer tests and nine public indexed-rebase cases. Complete raw snapshots and rebuilt node/edge/reverse-query oracles cover divergent histories, mapped-only objects, edited placement/deletion/opaque bytes, real Skip, restart/retained recognition, later/cancelled retries, stale publication, dirty/malformed endpoints, quotas and refusal without partial publication. Ordinary/observed request bytes and commitments agree; edited observations borrow actual selected raw bytes. The focused native-adapter run separately passes **329 cases, zero failures or ignores**.

Portable core/adapter suites remain **212/81 passed**, without failures or ignores. Formatting, strict native/portable lint, Windows GNU all-target strict lint, Android ARM64 compilation and portable WebAssembly compilation pass. Two initial strict-lint findings required only tuple-pattern simplification in acknowledgment branches; the final matrix uses the resulting unchanged source. Cross-compilation is distinct from target runtime. No hosted CI, native-vault mutation or new rebase performance measurement ran. Complete semantics/resources, permanent identity, ordinary integration index adoption, preserve-merges, signed reapplication, compensating undo and editor consumption remain unfinished.

## Tree edit depth and work

Tree edits now preserve the fixed depth-256 invariant of a valid inherited tree by checking affected descendants after insertion promotion or two-child deletion. Native writes and exact single-request transition replays use a fixed 32,000,000 additional structural-read allowance, shared across both requests of an atomic pair. Complete signed-history verification instead shares `MaintenanceLimits::max_shape_reads` (default 32,000,000, CLI `--max-shape-reads`) across its entire realization pass. Existing-key value updates retain their path-only shape behavior; reshaping can require O(N) affected-subtree scans. Canonical encodings remain unchanged, old invalid history is not silently rewritten, and the existing native-session benchmark reports precede this proof. See [tree edit limits](TREE-EDIT-LIMITS.md) for baseline assumptions, budget scope and failure/publication rules.

Protected native writers now have a separate private intrinsic-edge-height cache tied to one physical database handle, with at most 65,536 committed entries and 65,536 entries staged per write. Exact bulk-build/structural proofs and known same-shape value rewrites derive facts; each hit checks the subtree's new physical placement. Unknown heights, cold reopen, capacity limits and allocation fallback retain bounded cold proofs. Shared publication occurs only after the independent guarded `Completed` ACK; aborted and uncertain writes publish no stage. Entry ceilings do not bound RSS. Portable tree operations, full verification and exact transition reconstruction remain uncached, and a warm height is no retained-closure or inherited-validity proof. The [cached structural measurement](benchmarks/cached-structural-edits-2026-10-23.json) matches signed implementation `dcf6487f54c0b983b038cd36c0b507f41fc6c475`, with 124 unchanged build-input hashes. At 10M opaque records, six warm protected commits take 8.819–28.354 ms with 63–806 object reads; a separate reopened-handle promotion takes 30.728 seconds and 10,000,066 reads, followed by a 12.490 ms deletion with 805 reads. The six independent uncached main-transition proofs take 41.762–47.244 seconds. Complete initial/final payload oracles pass at every size, and all initial/main revision identities match the historical structural report. Whole-process peak is 4,259,544 KiB across construction, edits, proofs and oracles; it does not isolate cache overhead or establish an RSS improvement. Three raw observations per main operation and one cold-handle pair do not establish percentiles, cold-storage or geometry/editor capacity. [Benchmark results](BENCHMARKS.md) retain every sample; [tree edit limits](TREE-EDIT-LIMITS.md) document the fallback and trust boundaries.

The [structural-edit measurement](benchmarks/structural-edits-2026-10-23.json) matches signed implementation `d65788863fb8def9d98063f3a8b694dcfd72a576`, with 121 fixed build-input hashes and one executable across 100k, 500k, 1M and 10M opaque 16-byte records. Three alternating global-root promotions and two-child root deletions create six fresh revisions per size, restoring the exact initial root after each deletion. At 10M, raw protected commit observations span 45.427 to 77.225 seconds; separate exact-transition proofs span 45.714 to 80.946 seconds. Every measured commit reads at least N model objects; that named implementation precedes the private native height cache. Complete streaming initial/final key/value/count/hash oracles pass at all four sizes, including 10M; late receipt retries preserve the latest head and witness. Whole-process peak at 10M is 4,253,852 KiB, covering initial construction and all phases rather than proof memory alone. Initial/full-proof scans warm data between samples; these are three raw observations per operation, not latency percentiles, cold-cache results or geometry/editor qualification. [Benchmark results](BENCHMARKS.md) retain all observations, separate import/oracle timings and scope.

At this earlier bulk-builder checkpoint, before disk-backed staged import landed, construction accepted an ordered fallible stream and retained only the live Cartesian-treap right spine, bounded by the existing depth-256 invariant. A deterministic 4,096-key test matched the complete incremental root and object set; ordering errors and a late iterator failure were covered. Existing slice callers routed through this builder. This removed the builder's model-sized pending-node, traversal-work and saved-root vectors, but the then-current adapter import still retained its in-memory record/change maps and blob-ID vector. The later disk-backed staged-import measurement is recorded in [benchmark results](BENCHMARKS.md#disk-backed-staged-import-and-full-replacement-2026-12-01); its current shared-staging accounting refinement has not yet been remeasured.

## Bounded incremental identity comparison

The portable `tree::visit_changes` and native `Repository::visit_changes` enumerate ordered old/new opaque blob identities with explicit node-count, encoded-byte, change-count, pending-task and total-work caps. Native revision/tree reads share one pinned transaction. Treap key intervals handle reshaping; compatible equal subtree identities skip the root object itself and its descendants. Loaded structural nodes are bounded and checked, while value payloads and skipped closure remain unverified. Callbacks are provisional until success, and a failed native fetch can exceed the remaining accepted-byte allowance by one bounded structural node. See [incremental comparison](INCREMENTAL-COMPARISON.md) for exact counters and consumer responsibilities.

Successful comparison reports additionally expose the maximum physical depth actually loaded on the after side and the maximum positive depth shift of compatible identity skips. Complete structural and record walkers report actual maximum depth in the same traversal, with empty/leaf depth represented explicitly. These observations can support conservative calculations only with a privately trusted exact-before baseline; they do not construct private writer-height facts, validated session adoption or editor following.

The identity-only library primitive does not itself make BIMopen import or persistent integration incremental. Those paths and the CLI's complete-snapshot diff still validate/materialize full snapshots. Separate [native sessions](INCREMENTAL-NATIVE-SESSIONS.md) now support bounded record batches, and [native comparison/adoption](NATIVE-COMPARISON.md) stages complete bounded record deltas from a private validated baseline. Editor feeds, permanent identity and qualified semantic integration remain pending. The [comparison report](benchmarks/incremental-comparison-2026-10-23.json) measures this implementation at 100k, 500k, 1M and 10M opaque records. At 10M, a single changed value requires 70 tree-node fetches and repeated comparisons have p50/p95 0.236/0.347 ms; a highest-priority root insertion requires 98 fetches. Equal roots fetch no tree nodes, while native revision/health reads remain included in latency. These repeated identity comparisons exclude payloads and full graph verification; complete snapshot reference checks run only through 1M. The report does not qualify native building models, editor feeds, semantic integration or platform runtime performance.

## Experimental native-record adapter

The [BIMopen adapter](BIMOPEN-ADAPTER.md) supports exported native version-2 copies through an isolated versioned codec. Read-only native reads retain all supported metadata, element/type/view, blob, family and working-journal rows in one pinned snapshot. New-file exports preserve exact keys/values, use staged publication and refuse existing destinations. Future versions, unknown tables and unsupported envelopes fail explicitly; no original-file migration or automatic repair is performed.

`bimopen import`, `history`, `diff` and `export` exercise unattributed local versioning without a signing or voter prerequisite. Comparisons report raw-row changes and added/removed/changed native element envelopes, with saved or journal-overlaid element selection. Large native IDs are JSON strings; kind previews and output samples are bounded. Exact row equality is not geometric equivalence or semantic merge. The caller establishes document lineage; reusable native numeric IDs are not permanent global identities.

Two actual exported copies completed import, history, new-file export, reimport-with-no-change and full repository verification. One retained 251 rows (189 elements, 54 types, 4 views, 4 metadata); the other retained 253 rows (193 elements, 52 types, 4 views, 4 metadata). Both had empty blob/family/journal tables; synthetic tests separately cover those namespaces and unknown data. Source SHA-256 values remained unchanged. These are row-preservation checks, not editor-open or geometry qualification.

Native file import, full native diff and default integration profile 1 still materialize complete snapshots and additional comparison/projection structures. Current native export uses a staged streaming writer. The separate opt-in [profile-2 workflow](INCREMENTAL-INTEGRATION.md) derives bounded whole-record plans from a completely validated private base and complete endpoint deltas; it does not materialize all three native snapshots. Opening a native session validates the complete baseline once through a pinned tree/blob traversal, borrowing native payloads instead of building a complete native payload map. A temporary saved-u64 identity set remains O(saved IDs), bounded by the record quota; opening is still a full scan, not constant-memory validation or a process-RSS bound. Subsequent declared session batches check changed records and affected identity neighborhoods; separate session comparisons validate changed envelopes and complete touched Saved/Recovered neighborhoods before explicit in-memory adoption. Those two-way session paths leave native import/export and the full-snapshot CLI diff unchanged. The separate `bimopen integrate --incremental` path explicitly selects integration profile 2. Input limits do not bound total process memory; a one-object full-file import still examines the full snapshot. The earlier 10M opaque-store measurements do not qualify 10M native models. A direct incremental editor change interface, persistent identity mapping, semantic merge/conflicts, qualified recovered-state materialization and editor integration remain open.

## Incremental native-record batches

The experimental `repository::session` API supports local, unattributed native codec-2/projection-1 batches after a complete validated opening. Its shared validator also serves `NativeSnapshot::validate` and the full repository loader; manifest/project checks, canonical record projections and complete tree/blob hash validation remain required before a session baseline is accepted. Bounded previews return exact projected-envelope preimages. Preparation checks all declared namespaces, mandatory metadata, changed envelopes, aggregate record/byte totals and the final Element/Type/View placement of touched numeric identities. Point probes refer to the immutable baseline revision; they do not hold one native read transaction across the batch. The writer repeats exact branch-head and record preconditions atomically. Sessions borrow `&Repository` and intersect their request caps with the configured `draft_limits()` without mutating the selected handle's limits. Other sessions and external publishers can share the handle. A storage-profile upgrade retires the session, and a fresh batch commit rechecks the local-draft profile atomically inside the core writer transaction.

Prepared operations retain a private session association and an RAII count/byte reservation. Exact retained successes are transition-verified before stale-cursor rejection and return original receipts without cursor rewind. Core integrity, missing-content and storage failures invalidate further session use; ordinary caller bounds and conflicts remain recoverable. Fresh acknowledgment advances the derived cached baseline without a fallible post-write reload. Projection bytes and historical identities are unchanged; legacy read-only repositories gain no write permission. See [native sessions](INCREMENTAL-NATIVE-SESSIONS.md) for the cached diagnostic boundary, limits and in-process retry scope. Editor following/feeds, restartable prepared logs, permanent identity, semantic/dependency validation and signed session admission remain unfinished.

The [native-session measurement](benchmarks/incremental-native-sessions-2026-10-23.json) matches signed implementation `bfd7a104837e1619a4f73a1653aaa24ab67872e6`, with 117 unchanged build-input hashes and one executable across 100k, 500k, 1M and 10M structural Element fixtures. At 10M, full initial import takes 209.730 seconds and full session opening 128.372 seconds; 101 actual one-record commits have p50/p95 9.755/11.027 ms. Each preparation makes three point probes and copies 48 projected preimage bytes. The first 10M preview is 46.022 ms despite its 0.190 ms median. Whole-process peak is 6,953,940 KiB, including initial construction/validation and caches. Complete raw snapshot/root oracles run only through 1M; 10M uses sampled post-edit history/record checks. These measurements do not qualify real geometry, editor integration, wide batches or production capacity; [benchmark results](BENCHMARKS.md) retain separate phase statistics and boundaries.


The [streaming-baseline requalification](benchmarks/streaming-native-sessions-2026-10-23.json) matches signed implementation `5248402a1e40b4a934cd26310af1531996593ded`, with 119 fixed build-input hashes and the unchanged workload. Every initial revision and write-statistics object matches the earlier report. At 10M, complete import takes 200.774 seconds and borrowed complete session opening 123.260 seconds; durable commit p50/p95 is 9.245/10.997 ms. The first preview is 4.372 ms versus its 0.207 ms median, and maximum commit is 24.660 ms. Whole-process peak is 6,954,180 KiB, including fixture/import, complete opening and caches; it does not isolate session memory or establish a memory improvement. The 10M post-edit full oracle remains omitted. Separate runs and ordinary caches do not establish an isolated causal timing improvement; the new report does not qualify adversarial shapes, editor integration, semantic validity or stable storage.

## Read-only native operation verification

Native and indexed sessions now expose typed `retained_receipt(&prepared)` lookup. Each opaque batch must belong to its originating session. The native path checks the captured complete format in the pinned core lookup, independently verifies an actual retained revision transition and finishes with another health/format check on both hit and miss. It never falls through to a writer. The same helper serves ordinary commit retry, preserving fresh-write guards. Historical success does not require a matching current head/base; native/index cursors, evidence, patch ownership and pending usage remain unchanged. Ordinary dirty-archive support is preserved, while indexed sessions retain clean-Saved scope.

All **nine local checks pass on 228 unchanged Rust/Cargo inputs**. The complete host workspace passes **1,190 tests with zero failures**, across **91 summaries**, retaining twelve parent-worker/native-vault exclusions. The **17 additions** comprise eight private proof tests and nine public native/indexed cases. They cover writable-head absence without publication, real two-owner lost acknowledgment, consumed patches, later adoption and guarded head rewind, exact/conflicting transaction inputs, physical/session ownership, complete original-base reopening, dirty archive compatibility, capability changes and missing witnesses. Explicit adversarial legacy-read-only fixtures retain a matching core receipt header but forge its result root or remove its newly written blob: actual transition verification refuses and retires access. Those fixtures do not qualify protected-storage corruption recovery. A public comparison fixture was corrected to obey the existing exact-depth admission rule; no production guard was widened. The focused adapter run passes **346 tests, zero failures or ignores**.

Portable core/adapter suites remain **212/81 passed**, without failures or ignores. Formatting, strict native/portable lint, Windows GNU all-target strict lint, Android ARM64 workspace compilation and portable WebAssembly compilation pass. These are local checks, separate from target runtime, physical power loss and performance qualification. No hosted CI, credential-store mutation or new benchmark ran. Earlier numerical reports retain their exact signed source and scope.

A hit proves an exact historical model save, not editor consumption, authenticated authorship or shared confirmation. A miss is observed absence, not a reservation or permission to cancel a concurrent submit. Restart must reconstruct the exact intent at its original validated base; existing ordinary opening refuses a deleted branch. Durable journal authority, atomic model/outcome publication, deleted-branch recovery and working-file/editor acknowledgments remain separate requirements. The isolated editor prototypes are not part of this workspace test total or an integrated product claim.

## Atomic native local-save journal

The [native local-save journal](NATIVE-SAVE-JOURNAL.md) adds adapter-owned opaque journal preparation and genuine durable intent admission for an exact prepared native/indexed batch. Its explicit `GBNJS001` profile retains the complete original raw batch and plan under bounded canonical framing. A single-use journal lane is initialized explicitly; model, intent and completion transaction identities remain distinct and unchanged across retries. Preparation preflights lengths and combined configured core bounds, then reserves retained/transient payload and metadata on the same native pending ledger before allocation. Public decoded data and receipts cannot mint private validation evidence.

Fresh `commit_with_journal` publishes the actual private model request and its exact outcome in one protected core pair transaction. The private followup stamps a fixed model-CID slot in a prebuilt frame. A completion collision or either branch conflict aborts both fresh halves, preserving the durable intent. Only a genuine fresh durable paired acknowledgment advances native evidence and adopts the already-staged index, without fallible post-ACK I/O or allocation. Historical lookup/retry verifies both actual transitions and exact model-CID binding before current-base or consumed-patch guards; it preserves newer cached roots. Model-only progress refuses automatic completion. A completion-only claim cannot create its missing model. Observed absence is not a transaction reservation or cancellation authorization, and matching retained facts do not certify historical atomic pair origin.

All **nine local checks pass on 233 unchanged Rust/Cargo inputs**. The complete host workspace passes **1,215 tests, zero failures and twelve existing exclusions**, across **92 summaries**. The **25 new cases** comprise six codec tests, six private paired-proof tests and thirteen public native/indexed tests. They cover complete raw/reference oracles, all native namespaces, malformed and bounded framing, aggregate/shared quotas, distinct roles and foreign physical/session bindings, dirty ordinary archives, stale/colliding operations, both partial-state directions, deterministic exact-writer races, consumed patches/later adoption, actual close/reopen and exact original re-preparation. Adversarial legacy-read-only completion-root/blob fixtures independently demonstrate why matching headers and genuine model evidence are insufficient; they are not protected corruption-recovery qualification. The initial focused adapter run passes **370 cases**, and the subsequently added completion-only regression passes separately and in the final matrix.

Portable core/adapter suites pass **212/81 cases**, without failures or ignores. Formatting, strict host/portable lint, Windows GNU all-target strict lint, Android ARM64 workspace compilation and portable core/adapter WebAssembly compilation pass. No hosted CI, additional native credential-store mutation or new performance measurement ran. Earlier benchmark files remain unchanged. This local Rust API does not complete pending/completed discovery, read-only private intent recovery, queue ownership/cancellation, complete host capture, editor consumption, working-file materialization, permanent identity/codec migration, semantic validation or shared collaboration.

## Read-only native intent recovery proof

Native and indexed sessions expose `retained_journal_intent(&prepared, &journal)` for the exact originally re-prepared operation and template. It shares private binding and genuine transition verification with explicit admission, checks the complete captured capability in the pinned lookup, and finishes with health/format checks on hits and misses. A missing stage never invokes a writer or creates a branch. A returned opaque intent owns one fixed shared pending lease; dropping it releases that lease. Historical stages do not require matching current heads/cached base, and indexed lookup leaves consumed patches and current roots untouched. Fresh admission still reserves its complete return state before the guarded writer and performs no fallible post-ACK work.

All **nine local checks pass on 234 unchanged Rust/Cargo inputs**. The complete host suite passes **1,232 tests, zero failures and twelve existing exclusions**, across **92 summaries**. The **17 additions** comprise nine private stage-proof tests and eight public native/indexed tests; the focused adapter suite passes **388 cases**, without failures or ignores. Actual writable-head misses, fixed lease/count/byte boundaries, foreign physical/session evidence, later heads, consumed patches, real close/reopen and exact reconstruction, format/witness retirement and wrong-root/missing-BLOB legacy stage proofs are covered. The legacy fixtures demonstrate intrinsic transition checks, not protected corruption recovery. Source review confirms final hit/miss guards; no deterministic injected mid-method capability race is claimed.

Portable core/adapter suites pass **212/81 cases**, without failures or ignores. Formatting, strict native/portable lint, Windows GNU all-target strict lint, Android ARM64 workspace compilation and portable core/adapter WebAssembly compilation pass. No hosted CI, additional credential-store mutation or new performance measurement ran, and previous benchmark files remain unchanged. The delivered typed originally re-prepared lookup does not implement automatic pending/completed discovery, higher-level recovery-session construction, deleted-branch cold recovery, queue/cancellation authority or editor consumption. The [native journal guide](NATIVE-SAVE-JOURNAL.md) records the exact proof and resource scope.

## Complete native comparison and explicit adoption

The experimental `repository::session::comparison` API prepares complete owned raw-record deltas plus Saved/Recovered element summaries from an exact private native baseline. All changed namespaces remain in `raw_events()` independently of display-sample limits. Changed envelopes, mandatory metadata, project/projection bindings, exact commitments, totals and touched saved/journal neighborhoods are checked. The target may be historical during preparation; adoption requires the selected branch's observed head to match that exact target.

`PreparedNativeComparison` retains its originating session association, exact base summary/private evidence and a shared RAII reservation. Preparation reserves its configured maximum staging allowance plus fixed metadata; reported actual cumulative staging and accepted envelope/probe counters are separate. The ledger is per session and is not a global/RSS bound. The pinned structural walk and later immutable point probes have distinct read scopes. Unknown or excessive conservative target depth refuses without a token or hidden complete-snapshot fallback; a host may explicitly reopen a completely validated baseline.

Explicit `adopt_comparison` changes only in-memory cursor/evidence after health, profile, private-base and observed-head checks. It writes no model revision, merges no branch and provides no unconditional idempotent-repeat promise, even for equal revision IDs. Public summaries cannot mint adoption authority. The result is a bounded library building block; editor delivery, automatic following, permanent identity, semantic/dependency validation and shared admission remain unfinished. See [native comparison](NATIVE-COMPARISON.md) for exact limits, failure behavior and consumer publication boundaries.

The [native comparison measurement](benchmarks/native-comparison-2026-10-23.json) matches signed implementation `f60e190f0b4e6632113737c51ddb13924fb58f2e`, with 129 frozen Rust/Cargo input hashes and one release executable across 100k, 500k, 1M and 10M synthetic native Elements. After a complete baseline opening, 101 repeated preparations per mode compare the same six raw changes. At 10M, Saved p50/p95 is 4.051/4.966 ms and Recovered p50/p95 is 4.670/6.768 ms. Each call performs 352 structural node reads plus 25/31 native point probes and accepts 564/648 envelope bytes. Complete initial/final generated payload/count/hash oracles and both full-diff equivalence checks pass at every size, including 10M, outside producer timers. The 10M full import takes 189.680 seconds and the consumer complete opening 110.358 seconds; full initial/final loads take 121.461/115.767 seconds. Whole-process peak RSS is 6,955,172 KiB, including both complete snapshot maps and full-diff structures; it is not incremental session memory. The serial local workload checks explicit adoption, stale/historical refusal and an original retained transaction retry without cursor rewind. It does not qualify CPU parallelism, arbitrary edits, real geometry, editor/network use, full retained-history inspection or production capacity. [Benchmark results](BENCHMARKS.md) retain first/maximum observations, separate phases, configured limits and every raw sample.

## Incremental clean-saved integration

The experimental [profile-2 integration workflow](INCREMENTAL-INTEGRATION.md) uses the portable `delta_merge` classifier and private native endpoint proofs. `IncrementalIntegrationSession` validates a complete base once and reuses that exact repository/base/target association while subsequent calls rederive bounded endpoint deltas and audit typed workspace history. The cold-open free functions and separate CLI commands repeat complete base validation. These paths are serial; no CPU-parallel execution or latency guarantee is asserted.

All three states must be clean saved native codec-2/projection-1 data. Private journal-row/header observations derive during the same complete base walk and are updated through exact batches and comparison adoption; missing changes cannot establish cleanliness. Element/Type/View placements share one logical numeric key. Equal concurrent additions remain explicit conflicts, unknown supported raw bytes remain exact, and numeric grouping does not prove permanent identity.

Profile-2 plan/conflict/header/decision commitments are distinct from profile 1. A resolved candidate is a bounded request relative to ours, not a complete snapshot or preaccepted tree. Mandatory metadata, combined native totals and exact alternatives remain checked. An unchanged candidate still creates a genuine same-root model revision. Explicit unvalidated finalization uses one guarded paired transaction for model and workspace completion, with exact historical transition verification and no later-head rewind.

Preview production shares aggregate structural/probe/envelope/staging caps across both endpoint passes and logical neighborhoods. A covering preview lease and a separately capped candidate lease share the native session ledger. Candidate accounting includes fixed-ID validation/choice metadata, request copies and a conservatively precharged canonical encoding buffer. Configured repository caps are intersected, never widened. These are logical work/retention allowances, not process-RSS, disk, hard-time or stable-capacity guarantees.

The existing complete-snapshot integration path remains default profile 1. Profile 2 is selected explicitly through the new library namespace or `bimopen integrate --incremental`; no old history, native projection, workspace or model revision is rewritten. Qualified semantic/dependency integration, permanent identity, rebase, editor delivery, missing-content transport and shared collaboration remain open. Multiple-parent model history is a separate explicit profile-3 selection described above.

The [incremental integration measurement](benchmarks/incremental-integration-2026-10-23.json) matches signed implementation `aed34c893d48ac6b8fa2688cc986fcea1c18601a`, with 137 unchanged Rust/Cargo input hashes and one release executable across 100k, 500k, 1M and 10M synthetic clean-saved native Elements. Each reusable facade performs 101 active and 101 resolved inspections over the same seven affected logical keys and two conflicts. At 10M, active p50/p95 is 12.584/15.152 ms and resolved p50/p95 is 13.569/16.406 ms; the resolved maximum is 22.709 ms. Each preview uses 544 structural node fetches, 93 point probes and 1,927 accepted envelope bytes. The atomic model/completion pair takes 39.937 ms. Complete four-state generated key/value/count/hash oracles and full-planner/resolved-result equivalence pass at every size, including 10M, outside inspection timers. Full import takes 177.222 seconds and facade opening 104.430 seconds; two other setup openings take 106.164/106.577 seconds, and a later cold convenience retry includes a fourth complete baseline opening in its 78.135 seconds. This is a reopened handle in the same process, not cold OS storage. Whole-process peak RSS is 9,645,952 KiB across fixture/import, caches, four materialized selected snapshots, the full planner and reconstructed oracle result; it is not isolated facade memory. These local serial measurements do not qualify arbitrary deltas, long histories, geometry, editor use, network/shared admission, CPU parallelism or production capacity. [Benchmark results](BENCHMARKS.md) retain every raw observation, separate phases, limits and scope.

## Persistent local integration drafts

The default profile-1 [local integration workflow](LOCAL-INTEGRATION.md) provides a portable complete-snapshot three-way planner and restartable conflict workspaces on dedicated local branches. Clean saved inputs, verified common ancestry, deterministic context-bound conflict IDs and explicit choices preserve complete alternatives. Equal-byte concurrent additions remain conflicts. Workspace metadata never enters native model files; native projection/revision identities remain unchanged.

Canonical typed records and bounded replay of every workspace revision bind immutable source context and each actual tree transition. Bounded native point/revision reads check structural sizes before copies. Replayed acknowledgements additionally verify exact roots and required generated content. Missing/altered workflow-only references are rejected by typed inspection; generic backup verification alone does not prove those opaque links.

A local draft pair helper publishes target-model and completion revisions in one database transaction, with shared limits, actual project checks, exact retained receipt context and rejection of mixed historical/fresh outcomes. Process termination tests exercise before-publication and after-acknowledgement states. Starting a workspace can leave an empty branch if its separate initial commit fails; exact retry reuses that empty branch without resetting nonempty data.

Plans and results remain semantically unvalidated. Finalization requires explicit opt-in, rejects unresolved or structurally invalid candidates and uses target/workspace head preconditions. Invalid draft choices remain inspectable and repairable. These profile-1 model results retain one parent; typed references record base/other-source provenance and do not themselves establish multiple-parent history. Explicit profile 3 adds actual model parent edges separately. Persistent conflicts and resolution history are delivered; verified resolver identity, model/dependency validation, automatic rebase and shared review remain unfinished.

## Offline local-draft exchange

The independent `bimv-exchange` crate and `exchange init/publish/export/import/list` CLI implement complete-history local-draft transfer. A distinct versioned bundle wraps a pinned verified backup and stable immutable branch advertisements. Advertisements are forwarded unchanged; receiver tracking names depend on logical advertisement IDs rather than transport checksums. No incoming model head is installed over an owned branch, and repeated converged transfers create no new catalog revisions merely to acknowledge different transport bytes.

Private staging checks framing, canonical metadata, outer and inner checksums, complete retained graph closure, project, profile and advertised revision heads. Native intake verifies the source and target under an acquired target writer, then joins every retained object/transaction, selected tracking refs and optional catalog change in one immediate two-phase transaction. Matching IDs require exact bytes; conflicts roll back. Combined quotas include overlapping input work before deduplication. Signed profiles are explicitly unsupported by this exchange subset; hashes and origin labels provide no user authentication or admission.

The typed catalog additionally audits bounded append-only history, rejecting missing or removed observations, invalid intermediate states and copied transaction receipts outside actual local catalog ancestry. Historical exact retries bind the original guarded request and do not rewind later heads. New catalog publications preflight additional record and tree-audit work, reads and bytes before writing. A one-entry process-local cache can advance only from an already audited catalog after a fresh publication/import passes exact tree preflight and alias checks; native write epochs invalidate it for all other commits, current caller limits are rechecked, and cache indexes share `MaintenanceLimits::max_scratch_bytes`. Reopening starts with a cold audit. The ordinary same-head publish path reuses the audited alias set only while the repository epoch matches, then checks the incoming alias and record delta; stale-base publication still performs full candidate and alias validation. The 80-publication release regression measured 1.76–1.79 seconds before cache reuse, 0.43–0.45 seconds after cache reuse, and 0.16–0.17 seconds after the same-head fast path, with peak RSS around 11 MiB. The separate default-ceiling qualification publishes and verifies all 10,000 advertisements, rejects overflow, closes/reopens for a cold audit, and verifies all pages in 27.75 seconds with 221,816 KiB peak process RSS in one release run. This demonstrates the configured catalog ceiling and cold reopen for one local synthetic case; it does not qualify full-history bundle export/intake, concurrent writers, real BIM workloads or production latency distributions.

Exchange treats model bytes opaquely. It does not migrate the evolving native BIMopen format, extend its separately versioned adapter codec, validate geometry or rename imported integration workspaces. A combined CLI test transfers a native model branch, creates a new local conflict workspace, explicitly finalizes a structurally integrated candidate and exports native version 2 while preserving unknown metadata/header, blob and family bytes. See [offline exchange](OFFLINE-EXCHANGE.md) for guards, original-workspace naming, limits and complete-history versus physical-ref-layout boundaries.

## Model/history mutation recording

All authoritative native writers now use one opaque recording transaction, including initial creation, staged restore, ordinary and paired drafts, complete replica intake, authority/control/proposal operations, signed realization and deferred credential/policy writes. The underlying database and mutable tables have no production raw-writer escape through this boundary. Disposable verifier stores remain separate. Logical profile markers, canonical objects, request identities and backup encodings are unchanged. Protected physical metadata intentionally adds the versioned storage row.

A portable versioned mutation codec records table creation, typed keys and sequential exact before/after values with strict counts, size limits, a domain-separated checksum and EOF validation. Decoder events are provisional until the entire stream validates. Native recording writes a bounded private temporary spool and flushes it before native commit; errors poison the transaction, including handled logging/native mutation failures. A borrowed key is bound once so capture and application cannot select different keys through a stateful input. Successful capture observations occur only after native commit; aborts, exact replays and native commit failures do not publish them.

New replicas now retain exact redo and an independently synced prepared/completed floor. Guarded opening, live health/replay gates, pure read-only diagnostics and explicit completed-history reconstruction are implemented. Legacy replicas remain read-only and can be migrated by verified backup/restore into a new protected destination. Explicit, confirmed proposed-state recovery now coordinates independently known policy floors and exact retained host operations. Incompatible policy recovery, full administrative workflows and platform/power-loss qualification remain unfinished. The historical [temporary-capture measurement](benchmarks/native-mutation-capture-2026-10-23.json) exercises 100k, 1M and 10M distinct opaque records; at 10M the initial commit takes 137.638 seconds and twenty sampled single-record edits have median/p95 2.536/7.320 ms. Historical/current point checks pass. This measures temporary capture, not independent witness persistence or full current-source maintenance/recovery. The [durability plan](MODEL-HISTORY-DURABILITY.md) distinguishes acknowledged effects from unresolved prepared intentions and records the required all-profile/fault/platform acceptance matrix.

The [protected-storage measurement](benchmarks/guarded-storage-2026-10-23.json) matches implementation `07b9b05600bf19e0297fdd35856d6731e700504a` and includes all independent redo/floor/witness syncs inside commit timing. At 10M sixteen-byte opaque records, the initial model commit takes 155.084 seconds and twenty one-record edits have median/p95 8.731/10.052 ms. Retained redo totals 2,200,113,610 apparent bytes; whole-process peak RSS is 4,254,588 KiB. Historical/current point assertions pass. This is one short-history synthetic run, not geometry, full recovery/maintenance timing or target-runtime qualification. Raw sorted edit samples and independently verified source/binary hashes are retained in the report.

## Explicit prepared-storage recovery

The opaque inspector reconstructs the prior chain once, copies that private database, and replays only the next retained delta. It verifies both logical states, matches the actual isolated native copy by exact marker and full canonical snapshot, and binds a streaming fingerprint of the physical source (or its absence) to the confirmation. Snapshot references deny logical writes. A valid earlier ancestor qualifies only after exact retained lineage, extra suffix replay with matching before-images, and full proposed-snapshot equality; that extra work consumes the same aggregate floor/redo allowance. Opened but inconsistent/mixed state is refused; missing/unopenable storage is explicitly classified without guessing which state committed. Initialization can have an empty prior state.

The higher-level coordinator requires an existing independent account store. It first checks every declared root and known project floor while learning all compatible policy evidence, including other domains when publication is refused. After releasing that guard, it materializes the closed destination privately. A fresh final guard revalidates latest policy and exact already-retained host operations before publication; host finalization follows the new model. No missing policy operation is projected or implicitly replayed. Late failures preserve their status/report, and existing exact host recovery can continue on the new destination. This is proposed-only local recovery, not fresh user authorization, shared admission, or administrative resolution of incompatible policies.

Unix temporary directories are owner-only at creation; other targets require protected account-private temporary/destination parents and further ACL/runtime qualification. Source, destination and account store are disjoint. Expensive destination backup/restore/full graph checks run outside global host ownership; policy-history checks and one full source-file hash can still cost time under the final guard. The source remains unchanged and quarantined. Per-segment redo lengths/record ceilings are checked before decoding, including historical segments; reconstruction and physical-copy budgets remain explicit.

The [prepared-recovery measurement](benchmarks/prepared-recovery-2026-10-23.json) matches implementation `7da11d783ff920de1dc7054b537a3b68f48c4863`. Three recovery-phase totals are 9.916, 134.829 and 1792.839 seconds for 100k, 1M and 10M distinct sixteen-byte records. All three runs complete with preserved source database/witness hashes, retained history samples and exact transaction replay. The fixture constructs a Prepared witness over an already committed proposed state; it induces no crash and has no authority roots or pending policy operation. Whole-process RSS, phase boundaries and remaining qualification limits are recorded separately from ordinary edit timings.

## Executed checks

On 2026-12-24 the Linux x86-64 workspace at `01004f4` passed 1,771 tests
with zero failures and 21 ignored entries using Rust 1.99.0 and all features.
Formatting, all-target Clippy with warnings denied, and REUSE also passed.
The run includes native 2027 document-slot archival coverage and the Rust
editor client against a real supervised process, including immutable history,
guarded background comparison and exact record reads. The BIMopen plugin UI,
target-platform runtime behavior and production-model capacity remain
separate acceptance gates.

The protected-storage checkpoint exercises valid older native snapshots, missing/corrupt independent evidence, exact replay health, poisoned native commit outcomes, all-profile process termination, and reconstruction from both unreadable and missing native databases. A pinned-backend test reproduces active commit-slot checksum corruption after two acknowledged revisions; normal opening quarantines and explicit new-replica recovery preserves both revisions and original transaction retries. Source evidence is compared byte-for-byte before and after recovery. Normal opening still quarantines Prepared intentions. Explicit inspection/recovery now verifies both candidates and publishes a separately confirmed, policy-checked proposed state into a new destination; physical power loss and target runtime durability are not qualified.

The offline-exchange and native mutation-recording implementations were qualified locally; no hosted platform jobs were started for these changes. Hosted checks now require manual dispatch. The earlier successful CI runs below apply only to their named historical commits. Portable exchange identity tests and strict no-native-feature lint pass locally. Final local Android workspace compilation, Windows GNU all-target strict lint and portable exchange WebAssembly compilation pass. FreeBSD was not rerun locally because its target is unavailable; no installation or hosted run was performed. Cross-compilation remains distinct from target runtime qualification.

Local Linux x86-64 checks use Rust 1.99.0. The preceding retained-intent complete-workspace checkpoint with protected native storage, completed-history reconstruction, persistent integration, offline exchange and operational generic local rebase/CLI, retained cancellation, opt-in independent-value hashing, clean native-record replay and recognized-reference inspection with full scale-fixture vectors, owned edited conflict solutions, bounded reference impact and incremental native-batch reference maintenance, single-traversal indexed opening, explicit indexed comparison/adoption, indexed mapped-candidate native rebase, read-only retained batch verification and atomic native local-save journaling and read-only retained-intent verification records 1,232 passed tests with no failures. Coverage includes exact replayed roots, atomic paired publication, persistent choices, stale-head rollback and source-deleted workspace restoration. Twenty-one incremental-comparison tests (12 portable and nine native) cover randomized ordered-map equivalence, tree rotations, strict work budgets, provisional cancellation, structural corruption, conservative after-depth/skip-shift observations and a pinned native read that survives removal of not-yet-read nodes. A separate complete-walker regression checks actual maximum-depth observations, empty/leaf semantics, single-walk count compatibility and failure without a completed report; no baseline or adoption token is produced. Nineteen native-session tests additionally cover all raw namespaces, atomic placement moves, exact retries, private associations, resource limits, baseline invalidation and read-only safety. Fifteen native streaming-baseline tests cover complete pinned traversal, unchanged canonical projections, malformed/missing content and bounded validation; three portable shared-validator tests cover observation order, error precedence and quotas. Nine tree-depth tests cover hidden inherited tails after promotion or two-child deletion, legal depth-boundary operations, exact and shared shape-read allowances, charging failed proof fetches and bounded historical replay; native cases preserve head, receipt and witness state on rejection and verify retained transitions. Three maintenance-quota tests cover exact history-pass limits, sharing across signed realizations and zero allowance for value-only history, including bounded backup/restore nonpublication and canonical re-export. Seventeen private height-cache tests cover exact height composition, bounded admission, private owner association, staged/committed separation, conflict/poison handling and simulated allocation fallback. Three new guarded-lifecycle regressions cover Completed-only publication with abort/cold-reopen boundaries, contradictory facts before publication and corruption detection by uncached full verification despite warm heights. Five public native integration tests cover 10k-record warm and cold promotion/two-child deletion, value-only height transfer, aborted-pair nonpublication and 200 deterministic mixed mutations compared with an independent portable canonical-root/full-row oracle, including retained-history proofs and exact retries. These read-count checks do not establish latency or RSS guarantees. Ten additional private native-evidence tests cover completed revision/root/count/depth bindings, topology-neutral updates, writer-derived conservative bounds, historical retries, storage retirement and skipped-depth proof composition. Twenty-seven native comparison integration/safety tests cover full Saved/Recovered diff and complete raw-event equivalence, exact work/staging/pending caps, independent session associations, mandatory metadata/codec rejection, unchanged large resources, malformed targets and journal-masked duplicate placement, private-depth refusal with explicit reopening, live stale heads, profile upgrades and unchanged configured writer caps. Two scoped threads additionally qualify one fresh acknowledgment, one head conflict and explicit loser catch-up on the same repository; selected-state and complete retained-history verification follow both workers. These tests qualify local session concurrency correctness, not parallel comparison throughput, CPU acceleration or shared network admission. At that checkpoint, twelve tests were ignored by the ordinary runner: eleven subprocess workers were invoked by their parent process-termination tests, and the native-vault mutation test had been separately executed once under explicit authorization. The current portable no-native-storage suite passes 212 cases: 157 library tests, eight dossier integration tests, six merge-request vector tests, two graph-differential tests, seven tree-depth integration tests, seven reference-event vector tests, nine rebase-data vector tests, seven rebase-request vector tests, five guarded-request vector tests and four cancellation vector/boundary tests; the credential manager additionally passes 23 fake-store tests with native features disabled. Workspace formatting and Clippy across all targets pass with warnings denied. The adapter additionally passes 81 no-native-feature tests (40 library, nine merge, one comparison, eight reference-audit, eight reference-catalog, one fixed reference-scale vector, eight edited-resolution and six reference-impact cases) and strict portable lint; its native and CLI tests include unsupported versions, raw quotas before allocation, exact retries, table/key mismatches, source preservation, Unicode preview bounds and no-overwrite export. Final integrated Android ARM64 and Windows GNU checks pass; independent adapter/CLI Android checks, Windows GNU all-target strict lint and portable adapter WebAssembly compilation also pass; portable core and default-feature credential-provider WebAssembly checks also pass. These local checks are separate from hosted CI and device/runtime qualification. The single authorized local Linux native-entry result is described below; no Windows/macOS native-entry or reboot-persistence result is claimed.

At the preceding profile-2 checkpoint, the incremental-integration addition contributed 41 tests: six portable classifier tests (including independent canonical vectors and a 342-combination differential oracle against the complete snapshot planner), eight direct native producer/candidate tests, sixteen persistent/reusable-session workflow tests, eight adversarial/history-budget regressions and three CLI subprocess tests. Coverage includes complete mixed-namespace/result/export equivalence, all Element/Type/View placement directions, equal concurrent additions, hidden unchanged journals, exact and one-below aggregate budgets, shared lease release, precharged candidate scratch/encoding, invalid combined candidates, same-root provenance, profile upgrades, stale paired publication, forged initial/decision history, exact historical replay and source-deleted backup restoration of both workflow profiles. The CLI tests retain default profile 1, require explicit profile 2 and validate global option placement, complete internal conflict counts and quota failures without witness changes. That checkpoint's final 774-test workspace, strict all-target lint, portable suites/lint, cached Windows GNU all-target lint, Android ARM64 workspace compilation and portable core/adapter WebAssembly compilation passed locally; these are separate from target-runtime, model-capacity, editor/network and production qualification. No hosted platform jobs or additional native-vault mutation were executed for this addition.

The preceding initial-adapter workspace passed 406 tests, followed by one independently verified portable placement regression. The previous credential-lifecycle milestone passed 294 workspace tests; the earlier persistent-evidence milestone passed 146 workspace tests and 65 portable library tests. Those counts are historical context. Current executed coverage includes:

- Ten paired-draft tests and their invoked subprocess worker cover atomic two-branch publication, preparation/followup failure, exact retries, shared bounds, project mismatch and process termination before/after acknowledgement.
- Eight bounded replay/read tests reject self-consistent forged roots, missing/corrupt generated content and oversized structural/value reads without writes.
- Nine portable merge tests cover independent canonical hash vectors, placement, concurrent equal-byte additions, whole-record choices, journal refusal and invalid/bounded candidates.
- Fifteen workflow adversarial tests cover immutable context/transition history, canonical bytes, forged replay acknowledgements, stale finalization, retained source closure, repairable invalid choices and complete source-deleted backup restoration. Five separate CLI scenarios exercise restartable choices, exact historical retries, unchanged results, explicit unvalidated mode and output limits.
- Workspace unit and integration tests for history, branch isolation, canonical identity, deterministic tree shape, randomized edits against an ordered-map reference, empty-versus-absent values, retries, conflicts, rollback, limits, and concurrent conditional writers.
- Subprocess termination before commit and after a durable commit; reopened data and idempotent retry identity verified. The ignored subprocess-worker function is invoked by these parent tests, not an omitted acceptance scenario.
- Stored payload corruption detected by content hashing.
- A corrupted retry index cannot acknowledge a missing or mismatched revision; idempotent receipts verify their immutable revision context without scanning the model.
- Synthetic backend injection of capacity/write and flush failures: no local-durable receipt is emitted when persistence fails. These tests are not physical power-loss qualification.
- Malformed canonical headers, optional tags, truncated data, oversized lengths, and trailing bytes are rejected.
- CLI end-to-end draft creation/read/retry, error-channel behavior, malformed requests, and explicit unimplemented capabilities.
- Ed25519 known-answer vectors, strict signatures/keys, faulty-provider rejection, signing-session lock/expiry, signed control confirmation, role and domain isolation, historical revocation, policy ancestry, exact action/approval binding, dossier trust/checkpoint checks, and CLI public-evidence inspection.
- Journal upgrade/reopen and independent restore preserve unattributed history and exact signed envelopes; hostile archive checkpoints, table omissions, combined quotas, and a concurrent authority update during backup are checked.
- Journal controls and proposals retain original identities after revocation; wrong project/root, conflicting action IDs, known rollback/forks, malformed batch items and duplicate batch IDs fail. Atomic historical batches have instrumented linear control-replay coverage.
- Process-kill boundaries and synthetic capacity/flush errors cover journal upgrade, registration, controls and proposal/batch persistence, without claiming physical power-loss qualification.
- Signed-realization process-termination checks exercise before migration, after successful migration, and after acknowledged realization; reopening verifies retained history and retrieves the original successful receipt. Seven signed-storage failure modes cover write/flush errors without a false durable acknowledgment. These do not simulate physical power loss at every storage instruction.
- Native signed-realization tests for exact request/resource binding, independent action/transaction IDs, read-only preconditions, atomic failed writes, stable branch identities, competing branch heads, known-checkpoint guards, fixed signed limits, and retries after revocation.
- Forged result trees with coherently changed receipt links are rejected; complete retained declared resource graphs are checked, including unused resource entries. Shared payload verification avoids hashing the same stored resource for every historical descriptor.
- Nine cross-layer signed-edit integration checks, plus CLI coverage, exercise real local model updates, resource deduplication, proposal-versus-realization distinctions, source-deleted independent profile-3 restore/re-export, and all twelve tables under concurrent pinned backup. A checksum-recomputed reverse-index forgery and a restrictive resource cap fail restore without publishing a destination or retaining staging output.
- A regression check verifies that an exact authoritative-byte quota does not incorrectly consume the separate transition-overlay scratch allowance; a restrictive scratch quota still rejects bounded work explicitly.
- Signed credential activation and public enrollment/rotation/recovery tests cover distinct roles, proof/endorsement substitution, consumed challenges, exact known devices, cross-domain historical collisions, unknown legacy devices, complete signed activation sets, and preserved pre-activation retries.
- Fourteen-table V4 backup/restore, source-deletion recovery, concurrent policy updates during a pinned backup, checksum-recomputed credential/challenge forgery, stripped-profile downgrade and forged post-activation realization eligibility are checked.
- Lifecycle capacity/flush injection covers upgrade, activated-domain registration, enrollment, rotation and recovery; process-kill checks cover five completed lifecycle boundaries. These are not physical power-loss qualification.
- Protected-key manager tests use isolated fake stores; CLI tests verify zero store reads for invalid intent, separate-device public proof transfer, exact confirmations, permanent reservations and durable no-overwrite public locator publication before an uncertain external write. Negative signing subprocess tests use an unusable Linux secret-service endpoint.
- One separately authorized local Linux native-entry roundtrip passed creation/readback, new-backend unlock, signing/verification, lock rejection, deletion and confirmed absence. It was not repeated and does not qualify reboot persistence or other operating systems.
- Independent root confirmation, immutable pins, automatic rollback/fork rejection, bounded offline checkpoint proof transport, invalid-action-independent revocation learning, no provider ownership across prompts, and stale artifact publication rejection.
- Native prepare/drop/commit-failure tests ensure rejected policy/profile/project-wide reservation checks create no impossible pending barrier or published cache advance. Cached checkpoint checks retain the original verified policy without copying the entire history.
- Host trust tests cover protected owner/ancestor boundaries, exact pending recovery, immutable original receipts, completion-slot reservation, valid older-database restoration with redo, header-selection corruption, missing/corrupt/mismatched witness refusal, poisoned uncertain guards and subprocess termination at both host durability boundaries.
- Coordinated tests cover interrupted policy writes, original historical retries after later controls/domains, copied repository rollback, fresh-account observation of retained exact history, and preservation of competing revocations during failed recovery. Known conflicting policy remains remembered and its pending barrier is not force-cleared.
- Formatting and Clippy with warnings denied, including local Windows GNU all-target compilation/lint for the integrated workspace.
- Independent backup/restore, retained resources and branches, byte-identical re-export, and a save accepted concurrently with a pinned backup.
- Recomputed-checksum hostile archives, unsupported content, duplicate rows, missing dependencies, malformed branch names, and partial-output cleanup.
- Cross-checks of the portable core for WebAssembly and of the workspace for Android ARM64 and Windows GNU. These are compilation checks, not device/runtime qualification.

The initial CI run (run 39923421066) passed native Linux, Windows, and macOS formatting/lint/tests plus WebAssembly, Android ARM64, Windows GNU, FreeBSD, and iOS library checks for commit `5528f91`. The maintenance CI run (run 39926730096) also passed all five jobs for commit `a2ef66e`, including snapshot tests on all three native systems. The portable identity CI run (run 39929646822) passed all five jobs for `5ea3edc`. Later changes require their own verification. Platform-specific filesystem, credential, suspend/resume, and power-loss behavior still require qualification.

The independent host-trust CI run (run 39961401769) passed all six jobs for implementation commit `58ae0ad`: native Linux, Windows and macOS tests/lint, portable target checks, Apple library targets and Rust 1.90 minimum-version compilation. The Windows fixture inspects its abrupt-exit corruption image only after the child releases mandatory file locks. These filesystem/runtime checks do not execute additional native-vault entry operations or qualify physical power loss.

## Scale evidence

The [persistent integration measurement](benchmarks/local-integration-2026-10-23.json), matching `de2a5fa`, exercises 100,000 structural native fixtures with one conflicting edit and one independently selected edit. Start, one-choice resolution and atomic finalization take 1.589s/1.662s/2.820s; completed inspection and exact retry take 3.646s/2.868s. The complete candidate and original history are checked, with 41 stable source hashes and 185.39 MiB whole-process peak memory. These phases reprocess full snapshots, carry an explicit unvalidated-result flag and do not qualify geometry or 10M native-model capacity. Detailed boundaries are in [benchmark results](BENCHMARKS.md).


A separate [initial adapter measurement](benchmarks/bimopen-adapter-2026-10-23.json), matching `a77c7a1`, exercises 100,000 structural native element fixtures: initial import 0.794s, unchanged import 0.663s, one-element changed import 0.698s, and loading/comparing both versions 0.923s. Source/executable hashes and workload exclusions are recorded. These are full-snapshot adapter timings, not incremental edit latency or native geometry capacity; [benchmark results](BENCHMARKS.md) retain the detailed boundary.


The [synthetic measurement report](benchmarks/local-store-2026-10-23.json) records 100k, 500k, and 1M opaque 16-byte records, initial load, twenty single-record edits per size, peak process memory, and apparent database file length. Each edit verifies the edited value and the retained initial value. The benchmark is reproducible with:

```sh
cargo run -p bimv-core --release --example local_scale -- 1000000
```

This measures the local repository's incremental costs. It does not qualify heterogeneous BIM geometry, editor integration, view calculation, full history growth, network replication, signatures, or concurrent collaboration. Numeric production budgets and reference hardware remain D-10 work.

The [maintenance measurement report](benchmarks/maintenance-2026-10-23.json) measures full graph inspection, backup, restore, and canonical re-export at the same three record counts, with eleven retained revisions. This is still synthetic storage evidence, not heterogeneous BIM or long-history product qualification.

The [authority journal measurement report](benchmarks/authority-journal-2026-10-23.json) records exact-edit preimage preparation, in-memory signing, individual durable proposal retention, a 1,000-action batch spanning 63 historical plus one current policy checkpoint, and complete storage/journal verification over 100k/500k/1M opaque model records. These are retained intent proposals; model heads remain unchanged and referenced payload closure is not admitted. Preparation and signing are outside retention timers. Peak memory includes initial model loading and native caches. The report preserves binary/source hashes and explicit qualification limits; its numbers do not qualify applied edits or network collaboration.

The historical [signed-realization measurement report](benchmarks/signed-realization-2026-10-23.json), measured before the independent host-trust integration, measures 100 actually applied signed single-record edits over 100k, 500k, 1M, and 10M initial opaque records on one final executable. Each input resupplies a shared 1 MiB blob/manifest graph; full resource revalidation and immediate durability remain inside realization timings. At 10M elements, median/p95 realization is 19.265/21.112 ms; full verification, backup including verification, and independent restore including verification take 284.083/299.228/330.466 seconds. The process peaks at 4,254,376 KiB resident memory across initial construction and all phases. It verifies 20,003,216 native CAS objects, 101 revisions, 100 realized descriptors, and two resources; source deletion precedes independent restore and all value/history/retry checks pass. Larger benchmark-only load/maintenance quotas are recorded explicitly; the fixed signed profile remains unchanged. One run per size, sixteen-byte values, a short signed history, and ordinary OS cache state do not qualify real BIM capacity. The [consolidated benchmark report](BENCHMARKS.md) provides all measured workloads, timing boundaries, resource/memory definitions, and reproduction details.

The [host-trust measurement report](benchmarks/host-trust-2026-10-23.json) separately measures coordinated signed edits, independent root/policy persistence and source-deleted model restoration over 100k and 10M opaque records. Its executable matches implementation commit `6ad3327`, preceding subsequent host path/ownership portability fixes. At 10M elements, its 100 coordinated realizations have median/p95 22.573/29.044 ms; verification, backup with verification and restore with verification take 291.618/302.766/335.073 seconds. Peak whole-process RSS is 4,254,992 KiB. The unchanged policy and uncontended account store do not measure revocation traffic, large policy histories or protected key providers. These are separate exploratory runs, not an isolated comparison of host-trust overhead.

The [offline-exchange measurement report](benchmarks/offline-exchange-2026-10-23.json) matches implementation `c047d29` and records two complete replicas over 100k distinct eight-byte opaque records. Full export takes 3.007-5.020 seconds and full import 4.295-5.899 seconds across the four directional transfers. Whole-process peak RSS is 86,108 KiB; both histories and owned model heads survive, and the final import inserts no new objects, transactions, refs or catalog revision. Complete transfer verification remains in every timer; this is not incremental transport, native geometry or 10M exchange qualification.

## Acceptance evidence boundaries

| Requirement area | Current evidence | Remaining scope |
|---|---|---|
| AUT-01 through AUT-20, AUD-01/AUD-03 (partial foundation) | Signed attestations and typed intent, separate subject roles, exact confirmations, durable journal evidence/retries, transactional known-checkpoint guards, revocation-aware historical batches, atomic local signed-edit realization with retained declared payloads, and independently confirmed host roots/policy floors with exact interrupted-policy recovery. | Further native-provider and host-store platform qualification, root lifecycle, incompatible pending policy reconciliation, administrative recovery and shared audit floors, organization identity federation, authenticated/signed-profile intake, quarantine and importer evidence, shared admission/ordering, transport identity, and full audit/authentication qualification. Profile 4 implements project-wide key-role reservations and retained enrollment/replacement ceremonies; these do not qualify the complete authentication system. |
| DUR-05, AT-35 | Concurrent draft and authority updates are accepted while backups retain their pinned older views. | Future external pack retention, application materialization, and physical power-loss qualification. |
| DUR-06, AT-36 | Bounded regular-file parser; checksum, checkpoint, ordering and complete graph checks; staging before publication; hostile and truncated archives rejected. | Authenticated/resumable transfer, signed-profile intake and future profile data. |
| DUR-07, AT-45 | Restore after deleting the source test repository; historical resource and receipt retention; canonical re-export match. | Browser persistence, full application assets/adapters, recovery administration, and long-history/platform qualification. |
| DAT-05, SYN-03 | Full closure of the implemented local-profile snapshot, including history outside branch heads. | Authenticated remote synchronization, shared admission records, and closure of action kinds/payloads outside the implemented opaque-edit realization profile. |

No complete shared-collaboration acceptance scenario is certified by these local-profile checks.

The earlier corruption probe demonstrated why ordinary content/hash verification is insufficient: after two acknowledged local-draft commits and abrupt process termination, damaging the primary commit-slot checksum let an unguarded backend select the preceding internally consistent revision. Protected native replicas now anchor all authoritative writes with retained exact redo and an independent model/history floor. The regression quarantines that older state, and completed-history reconstruction preserves both acknowledged revisions and original transaction identities. Explicit Prepared recovery additionally verifies prior/proposed state and any accepted retained ancestor before publishing only the confirmed proposed state into a new replica, subject to independently known policy floors and exact retained host operations. The Prepared source remains unchanged and quarantined. Administrative resolution of incompatible policy, verified checkpoint coverage, and long-history/filesystem/platform/power-loss qualification remain open before a stable native-storage claim. Automatic backend repair, an immediate commit or an internally valid older graph is not sufficient evidence of acknowledged-history preservation.

## Resumable archive transfer, pinned inventory and selected-save recovery

The native [resumable transfer API and CLI](RESUMABLE-TRANSFER.md) retain complete canonical archive-row chunks in an exclusively locked private cache. A reusable Sender validates one manifest and pins one source descriptor; per-chunk reads do not rescan the complete manifest. A Receiver validates its initial cache inventory once, then accounts for new retained chunks incrementally under exclusive ownership. Explicit resume can clean only recognized bounded unpublished temporaries, including the exact Unix two-link publication window; strict status/missing inspection never initializes or repairs state. Caller-pinned manifest, bundle checksum, catalog context and transaction identity guard publication. Preliminary verification and actual import share all six cumulative typed-event audit counters and inherited deadlines. Import return data is prepared before native acknowledgment; captured catalog observations may be historical under concurrency. Complete source export, final verification and native history union remain complete-history operations. This adds no socket service, authentication, sparse intake or automatic model integration.

Portable deltas use a separate versioned manifest over the same cache,
sender and receiver. The core wire inspector and atomic importer share
object framing and checksum validation. The target verifies the exact
base and head closure and creates a received reference only after
transport is complete. Wire limits can be smaller than the native
closure being verified. The local CLI exercises partial receive, a
second process resuming the remaining frames, source removal, missing
base refusal, exact import and idempotent retry. The focused exchange
library and CLI suites pass 91 tests on Linux, and strict all-target
lint passes for the three affected crates. CLI compile checks pass
for Windows GNU and Android ARM64. See [resumable delta
commands](RESUMABLE-TRANSFER.md#resume-a-portable-delta) and the
[256 MiB base measurement](BENCHMARKS.md#resumable-delta-over-a-256-mib-base-2026-11-10).

A [recipient revision offer](OFFLINE-EXCHANGE.md#portable-incremental-bundles)
adds base selection to the portable exchange path. It walks a bounded
prefix through all parents. The sender searches for the closest offered
ancestor using the same pinned snapshot as delta export. The normal
native verification still checks both selected closures. An exact
head/base match verifies that closure once. The CLI regression covers
divergent replicas, a selected second merge parent, an insufficient
offer, stale heads, graph budget refusal, byte identity against explicit
export and preservation of the receiver's working branch. The
[256 MiB offer measurement](BENCHMARKS.md#portable-delta-base-offer-2026-11-10)
covers exact changed and empty delta comparison. The focused CLI and
revision graph suites pass 21 tests on Linux, with strict all-target
lint for the affected core and CLI crates. Compile checks pass for the
Windows GNU and Android ARM64 CLI and for the portable WebAssembly core.

The core [pinned replica inventory](REPLICA-INVENTORY.md) holds one completely verified LocalDraft read transaction, including every historical immutable object, physical reference, transaction receipt and retained reference event. A complete logical commitment precedes ordered bounded pages and range reads. Page storage is reserved once under row/descriptor caps. Private cursors belong to their pin; bounded durable navigation checkpoints require a fresh fully verified matching inventory after reopening. Point reads hash the complete selected value, and page lookahead consumes cumulative work. Native verification, reference-name preflight and commitment scans remain explicit initialization costs; this is no persistent verification shortcut or sparse-replication protocol. Replica labels are cloneable storage context rather than machine or user identity.

The adapter [selected-save recovery owner](SELECTED-NATIVE-SAVE-RECOVERY.md) read-only reconstructs one exact pending/completed local-save journal selection using the original baseline, actual private prepared batch, canonical template and genuine verified-intent token. Explicit continuation uses the existing guarded atomic pair writer for unresolved pending work; historical completed work is verified without moving editor state, and model-only retention never triggers implicit repair. Only fixed observation assignments follow a fresh durable acknowledgment. Lane discovery, cancellation authority, external editor consumption, materialization and semantic validation remain separate work.

At the archive-transfer and selected-recovery checkpoint, the complete host-workspace suite passes **1,297 tests, zero failures**, across 96 summaries on **249 unchanged Rust/Cargo source inputs**. Thirteen top-level exclusions consist of twelve subprocess workers exercised by parent tests and the separately authorized native-vault test, which was not repeated. This adds 65 executing cases to the preceding 1,232-test checkpoint: 17 inventory cases, 22 selected-save cases, 18 native transfer cases and eight CLI cases. The portable core/adapter suites pass **212/81 cases**, with no failures or ignores. All nine local gates pass: formatting, strict whole-workspace all-target lint, both portable suites, portable all-target lint, Windows GNU all-target strict lint, Android ARM64 workspace compilation, portable WebAssembly compilation and the complete host-workspace suite. Cross-target compilation does not qualify target runtime. Focused integration first passed 47 public cases with one parent-invoked worker; the complete matrix also covers the new module-unit cases and final CLI deadline regression. Tests include actual process-exit lock release, close/reopen recovery, complete DAG/event history, shared cache reuse, explicit identity/transaction/catalog refusal, exact/below six-axis typed work with all four native passes nonzero, and preserved local model heads. These checks do not establish production capacity, physical power-loss safety or authenticated network collaboration. No hosted CI, native-vault mutation or new performance/capacity measurement is part of this addition; historical benchmark artifacts retain their original provenance.

## Paired inventory, explicit cache lifecycle and catalog acknowledgments

The [paired replica inventory](PAIRED-REPLICA-INVENTORY.md) consumes two actual same-project, exact-profile verified native pins. It returns bounded ordered SourceOnly, TargetOnly and Different observations without authorizing merge, intake, reference movements or removal of target history. Equal object IDs require actual borrowed-byte equality; divergent receipt/event keys remain explicit conflicts. Per-page scan/output limits, per-pair cumulative work, both native pin budgets and cooperative lifetimes remain active. Equal prefixes can return empty pages with advancing private continuation; no durable pair cursor or whole-inventory allocation is exposed. Each fetched row still performs an ordered native seek, and initial verification/commitment costs remain complete.

[Explicit cache maintenance](TRANSFER-CACHE-LIFECYCLE.md) uses the existing exclusive private cache ownership to retire a selected transfer, optionally collect unreferenced chunks, or collect explicitly without retirement. Every surviving valid manifest protects its chunks, including incomplete transfers. A bounded canonical retained plan guards deletion; exact retry resumes recognized missing removals, while only the most recent completed receipt remains replayable under its predecessor guard. Completed retry synchronizes that receipt and cache directory without repeating deletion, including when a later receiver recreated the same transfer. Unknown/corrupt state and truncated initial control temporaries are preserved/refused. Specified real process-exit windows and synthetic pending fixtures remain separate evidence, with no portable physical power-loss guarantee.

Catalog initialization/publication now stage successful result facts before a fresh native acknowledgment. Local publication validates prospective aliases before writing, preserving matching-alias compatibility while refusing wrong aliases without consuming the transaction. Retained initialization and raced publication replays verify actual transitions; historical publication additionally requires current typed catalog ancestry. A counterfactual test on the preceding published implementation reproduces the wrong-alias error after durable catalog mutation; the corrected implementation requires complete backup/database/witness equality on refusal.

At the paired-inventory/cache-lifecycle checkpoint, the complete host-workspace suite passes **1,329 tests, zero failures**, across 100 summaries on **256 unchanged Rust/Cargo source inputs**. Fourteen top-level exclusions consist of thirteen subprocess workers exercised by parent tests and the separately authorized native-vault test, which was not repeated. The addition contributes 32 executing cases: ten paired-inventory cases, nineteen cache-lifecycle cases and three catalog acknowledgment regressions. Focused public integration passes 23 cases. Portable core/adapter suites pass **212/81 cases**, with zero failures or ignores; the portable exchange suite separately passes **two cases**. All nine matrix gates pass: formatting, strict workspace all-target lint, both portable core/adapter suites, strict portable core/adapter lint, Windows GNU strict all-target lint, Android ARM64 compilation, portable WebAssembly compilation and the complete host suite. Portable exchange tests and its strict all-target no-default-features lint also pass on the same frozen sources. Target compilation remains distinct from target runtime.

The final host suite uses the ordinary parallel runner. One hard-link fixture retries only exact transient lock-busy replies at quiescent reopen points; its negative cases require the actual metadata or identity error, and timeout cannot count as expected refusal. Production ownership remains nonblocking. No serial-only run substitutes for this integrated evidence. The process-exit cases cover pending-plan publication, planned removal, directory removal, completion-byte and completed-retry synchronization boundaries; synthetic pending-byte fixtures remain separately identified. No hosted CI, native-vault mutation or new benchmark was run. Historical measurement artifacts retain their exact source provenance.

## Adapter boundary and local workflow consolidation

At the document/CLI consolidation checkpoint, the [adapter contract](ADAPTER-CONTRACT.md) recorded the accepted format-independent architecture, structured exact-record versus opaque exact-file guarantees, host-owned permanent identity/schema/batches, historical readers and the staged consolidation/transfer plan. That checkpoint did not yet implement the new traits, generic conformance suite or opaque adapter; the following implementation checkpoint does. New unrelated feature growth remains stopped while that ordered work proceeds. No adapter was moved and no external repository was created. README presents five local actions; detailed API and compatibility distinctions remain in the guides.

The already-in-flight [cache inspection](TRANSFER-CACHE-DISCOVERY.md) and [local replica comparison CLI](PAIRED-INVENTORY-CLI.md) are integrated and qualified. Cache inspection does not initialize, repair, synchronize or delete cache state; completed phase observations are not durable acknowledgments. Paired comparison requires two actual fully verified native inventories and returns bounded redacted metadata prefixes with explicit completion/truncation. It does not merge, delete, move branches or authenticate users. Native opening still processes complete history.

The local integration CLI now chooses one internal mode and performs common option/command checks before file or repository access, including the edited route. Existing defaults, flags, stored workflow formats, numeric compatibility fields and backend request bytes remain unchanged. This is internal consolidation, not the future generic integration/rebase writer. Replica comparison debits original invocation elapsed from both native maintenance and typed-audit allowances separately for each source/target boundary; a cooperative post-serialization check relabels late results as bounded incomplete prefixes.

At that consolidation checkpoint, the complete host suite passes **1,376 tests, zero failures**, across **103 summaries** on **262 unchanged Rust/Cargo inputs**. Fifteen top-level exclusions consist of fourteen subprocess workers exercised by their parent tests and the separately authorized native-vault test, which was not repeated. The 47 executing additions over the 1,329-test checkpoint are 22 cache-discovery cases, 18 paired-CLI cases including original-clock/final-output regressions, and seven integration-dispatch cases. Portable core/adapter suites pass **212/81 cases**, with no failures or ignores; portable exchange separately passes **two cases**. All nine local format, strict lint, portable-suite, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. Portable exchange strict no-default-features lint also passes. Compilation is distinct from target-runtime qualification.

Final host execution uses the ordinary parallel runner. Earlier integrated runs exposed transient lock inheritance in quiescent cache fixtures while other test threads forked subprocess workers. A shared test-only helper now retries only the precise busy result at those fixture boundaries and panics on timeout; expected-error tests cannot pass because of persistent contention. Production locking remains nonblocking and intentional busy-refusal integration tests call production APIs directly. No hosted jobs, new native-vault operation or new performance/capacity measurement was run. All 24 historical benchmark JSON artifacts and their maintained results document remain unchanged.

## Portable adapter contract and opaque files

The initial [adapter contract](ADAPTER-CONTRACT.md) is implemented in the portable `bimv_core::adapter` module. It provides bytewise namespaced records, explicit identity/reconstruction/reference capabilities, candidate-validation result types and the reserved unimplemented field-merge proposal shape. Canonical `GBAD` declarations and `GBAR` records have independent literal framing/hash vectors. Declarations are committed through new model roots; existing core revision bytes and legacy adapter roots are not rewritten. No dependency or storage capability was added.

At this implementation checkpoint, reusable conformance checks compare complete independent literal record/identity/reference expectations, repeat imports and test reconstruction. Structured reconstruction requires a caller-supplied independent decoder; a self-consistent encoder/decoder roundtrip alone is explicitly `NotExercised`. Exact opaque reconstruction compares all original/output bytes. The later `check_candidate_validation_case` exercises a declared candidate validator against an exact fixture and reports its actual outcome; advancing incremental equivalence and persistence still need separate qualification. These are fixture observations, not semantic validation or publication authority. The default outcomes remain `NotInspected`, `NotValidated` and unsupported field proposals.

The opaque adapter stores fixed ordinal chunks and a bounded versioned length/count/digest manifest, including empty files. It checks limits before input/allocation, grows one chunk buffer geometrically with charged allocation overlap, validates the complete reconstruction inventory and verifies the final SHA-256 digest. Read chunk size comes from the stored manifest. Binary comparison fully verifies both files before emitting fixed-block differences and retains only block fingerprints. It scans both files and is not a sparse comparison or automatic merge. All callback boundaries preserve the original accounting scope, cancellation/deadline and cumulative limits; foreign replacement contexts are refused without releasing their unrelated reservations. Cooperative limits do not preempt arbitrary host code or certify total process RSS.

The native bridge validates a complete `NativeRecordSnapshot`, stages a new model and prepares/commits bounded generic batches against exact project, revision, declaration and projected BLOB preimages. It captures the complete storage capability tuple and model/field bounds, rejects swallowed callback errors before publication, and preserves exact historical retries without rewinding a later branch. Initial import retains a complete bounded request; it is not constant-memory import. At this checkpoint the bridge was stateless: advancing sessions and retained pending leases were deferred to the following extraction. It does not integrate a real editor feed or make a semantic-validity claim.

The complete host suite passes **1,425 tests, zero failures**, across **106 summaries** on **273 unchanged Rust/Cargo inputs**. The same fifteen top-level exclusions are fourteen parent-invoked process workers and the separately authorized native-vault test, which was not repeated. The 49 additions comprise twelve codec/context/default-operation cases, twenty-one generic adapter/conformance/native cases, eight opaque reconstruction/history cases and eight binary-difference cases. Portable core/adapter suites pass **252/81 cases**, with no failures or ignores. All nine local format, strict lint, portable-suite, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. Target compilation remains distinct from runtime qualification.

Full runtime qualification uses actual host filesystem ownership. An isolated filesystem view in which a protected ancestor appeared foreign-owned refused a preexisting trust-store fixture; the unchanged sources pass with actual ownership. No protection rule or test assertion was weakened.

Independent literal oracles cover unknown/binary/present-empty structured records, exact opaque bytes, missing/duplicate/corrupt rows, hostile lengths, exact/one-below budgets, cancellation, context replacement and swallowed failures. Native tests compare actual roots against independently framed records, remove original sources, restore complete history and verify retry/refusal leaves stored bytes and active heads unchanged. No opaque CLI commands, BIMopen contract refactor, host GUID/schema implementation, generic session owner or unified integration/rebase path is delivered by this checkpoint. No hosted jobs, new native-vault operation or new performance/capacity measurement ran. All 24 historical benchmark JSON files and their results document remain unchanged.

### Opaque file commands

`bimv opaque save` writes a complete first revision or a guarded
change to the selected prior revision. The default adapter uses
256 KiB blocks and accepts local inputs through 256 MiB. The generic
native staged writer keeps a sorted record index in memory and encoded
payloads on temporary storage. It streams the canonical draft request
hash, preserves existing revision identities, and shares writer
admission, head checks and receipt persistence with the ordinary
draft path. Updates verify the prior artifact and persist only changed
records. Exact retries compare the retained revision with the complete
candidate projection before returning the original receipt.
`bimv opaque export` verifies the full digest before publishing a
new output file. `bimv opaque diff` reports both file digests and
bounded changed-block samples. See [opaque file history](OPAQUE-FILES.md)
for commands and limits.

The CLI suite passed 146 tests with zero failures, including exact
restoration of binary and empty files, stale-head refusal, retained
retries and no-overwrite export. A separate 15 MiB local smoke run
saved and restored the exact bytes, updated one block and verified the
repository. CLI lint passed on Linux and Windows GNU. Android ARM64
CLI compilation passed.

The staged writer has separate Linux checks for an exact 16.25 MiB
save, single-block update, retained retry, diff and restore. The
small-file history check pins revision IDs from the pre-staging
writer. The focused native draft tests and strict core and CLI
lint pass on Linux. The [256 MiB local measurement](BENCHMARKS.md#disk-staged-opaque-file-save-2026-11-10)
covers save, update, retained retry, diff and exact restore with the
optimized executable. Windows GNU and Android ARM64 CLI compile checks
pass. The runtime measurements cover Linux.

## BIMopen contract views and shared session ownership

The in-repository BIMopen adapter now implements `ModelAdapter` and exposes borrowed `SnapshotRecordSource` rows through the public contract. Namespace is the original one-byte native key tag; key is its unchanged payload and values remain raw bytes. Permanent identity is not inferred: numeric element/type/view/family keys remain lineage-scoped and reusable; metadata, binary resources and journal addresses carry representation identity. A borrowed raw view does not validate native framing, clean state or model rules. Contract reference results remain `NotInspected`, validation remains `NotValidated` and field proposals remain unsupported; the separate legacy reference APIs retain their previous incomplete coverage.

Generic `native::import_file_model` now drives a `FileAdapter` decomposition directly into private staged storage before committing one initial model revision. The caller-supplied declaration must exactly match the adapter descriptor, the reported record count is checked against observed records, and unread trailing source bytes are refused. Structured imports retain exact address/value records; opaque imports can preserve exact file bytes. A false count, descriptor mismatch, unconsumed input, quota refusal or adapter error publishes no revision. The temporary index and its buffered rows use the shared operation staging cap; payload spool bytes remain subject to the separate configured disk cap. No semantic validation or identity proof is inferred.

Generic `native::export_file_model` checks the snapshot's committed descriptor against the selected adapter, invokes bounded recomposition and validates the reported record count. Tests cover a structured export and descriptor mismatch before output. As required by the streaming interface, sink bytes remain provisional until success; atomic filesystem publication belongs to the host/CLI path and does not require holding the whole output in RAM.

Native `LegacyRecordSource` validates the exact old project-bound projection-1 manifest, canonical keys, projected IDs and core hashes, then exposes the same address/raw-value view without writing declarations or rewriting history. It checks native and operation limits separately, preserves present-empty/absent distinctions and checks captured full storage capabilities. Opening and enumeration use complete pinned traversals; repeated visits are not sparse reads or reusable writer proofs. A small frozen backup and literal JSON expectations retain historical IDs, BLOB commitments, roots, revisions and transaction/request data. Tests restore this older archive and compare exact projected rows and unchanged repository bytes after reads and refusals.

Generic native `SessionOwner` now supplies repository/full-format capture, opaque association, sticky retirement and shared retained-operation leases to the existing BIMopen sessions and their comparison/index/journal/integration/rebase owners. Historical openings retain one shared quota pool and distinct in-process associations. Public legacy summary/prepared types remain concrete original types; overflow, ordinary quota, poison and retirement errors retain their existing adapter mappings. The native cursor and its model/depth/clean evidence remain the single existing authoritative state. This extraction does not introduce a second cursor, arbitrary-request proof constructor, generic advancing session or new publication path. Retained-first retries, exact transition verification and infallible adoption after fresh acknowledgment retain their prior control flow.

The native record enumerator now exposes structural and BLOB preflight events before provider hashing, followed by verified borrowed values in the same pinned read. Both contract-native readers use the current shared work allowance at these boundaries; key/sink work cannot leave a stale allowance for the next BLOB hash. Preflight receives only bounded lengths/identities, never unverified payload bytes. Structural reads require node framing before using the node-size allowance. Existing enumeration delegates through the same implementation and retains its verified-value callback behavior. No storage format, capability family or canonical request/revision encoding changes.

The complete host suite passes **1,446 tests, zero failures**, across **107 summaries** on **277 unchanged Rust/Cargo inputs and three frozen compatibility fixtures**. The twenty-one additions are six ownership/lease cases, three preflight-enumeration cases and twelve BIMopen contract cases. Fifteen top-level exclusions remain fourteen parent-invoked subprocess workers and the separately authorized native-vault test, which was not repeated. Portable core/adapter suites pass **252/88 cases**, with no failures or ignores. All nine local format, strict workspace lint, portable suites/lint, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. Cross-target compilation is not target-runtime or physical power-loss qualification.

At this ownership/record-view checkpoint, generic advancement, unified integration/rebase orchestration, generated host schema, permanent GUID projection 2 and a real editor change feed were still unfinished. No adapter repository was moved or created, no hosted job or native-vault operation ran, and no new performance/capacity result is claimed for this extraction. Existing historical benchmark artifacts remain unchanged.

## Advancing generic record sessions

Native `RecordEditSession` now checks a generic model once and advances its single current snapshot after bounded point-read batch preparation. Private prepared values retain the exact owner association, original request/base and checked resulting model counts/bytes. Lifetime RAII pending limits cover retained buffers across fresh contexts, borrowed retries and owner destruction. Preparation releases its own transient staging on success/refusal, preserves caller-owned staging and cumulative work, and finishes with a cancellation/deadline check. Present-empty, deletion, unknown records and binary addresses remain distinct; declaration changes require fresh opening.

The ordinary BIMopen batch path and generic sessions now share core `SessionOwner` retained-request verification and capability-guarded single-model writing. Exact historical outcomes precede current-base guards; raced replay is independently verified and never rewinds a cursor. Only genuinely fresh durable acknowledgment adopts precomputed revision/totals, with no fallible post-acknowledgment read, allocation, callback or clock check. Commit is a separate explicit atomic action bounded by repository writer/verifier limits; it does not preempt storage through the preparation clock. Storage services do not mint model or admission proof from arbitrary requests. Legacy native summaries and private depth/clean evidence remain in their existing wrapper, with no duplicate authoritative cursor.

Tests include an independent literal-record/full-import oracle; historical retries after later writes; separate in-process and physical-replica owners; exact retained count/byte limits; late real cancellation/deadline and staging cleanup; distinct whole-model count/byte growth limits; preparation under an input budget too small for full enumeration; exact and changed-request publication races; forged retained roots; capability retirement; and pre-writer refusal followed by successful retry. Actual BIMopen raw records also advance through an explicit new generic test branch while original projection-1 history remains unchanged. These operations remain semantically unvalidated and do not establish a live BIMopen feed or file materialization.

The complete host suite passes **1,458 tests, zero failures**, across **107 summaries** on **279 unchanged Rust/Cargo inputs and three frozen compatibility fixtures**. The twelve additions are eleven generic advancing-session cases and one BIMopen contract/session integration case. The same fifteen top-level exclusions remain fourteen parent-invoked subprocess workers and the separately authorized native-vault test, not repeated. Portable core/adapter suites pass **252/88 cases**, with no failures or ignores. All nine local format, strict workspace lint, portable suites/lint, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. Cross-target compilation remains separate from target-runtime and physical power-loss qualification. No legacy route or codec was removed, no automatic history migration was added, no host adapter repository was moved, and no new performance measurement is claimed. At this advancing-session checkpoint, paired journal storage consolidation, unified integration/rebase, generated host identity/schema and editor consumption were still unfinished.

### Atomic model followups

Generic `RecordEditSession::prepare_pair` consumes a private model batch, checks and retains an immutable ordinary LocalDraft completion template, and binds one checked 32-byte zero placeholder to the eventual model revision. Lengths, canonical request shape, distinct branches/transactions and combined core limits are admitted before writer entry. The shared shape validator is the original request validation extracted without changing canonical bytes. Logical lifetime retention covers the template, two per-call frames and conservative encoder scratch; operation input/work/staging and caller-owned buffers remain separate. Cancelled, malformed or over-limit preparations release consumed ownership without writing or retiring a valid model baseline.

Core `SessionOwner` now shares exact retained-pair lookup and atomic publication with native BIMopen journals. Intent admission uses the existing common single-request services. The adapter keeps native framing, batch binding, intent tokens, consumer/generation rules and recovery interpretation; it passes only a fixed slot location and staged bytes to the core. No host callback runs inside this higher-level pair writer. Missing outcomes cannot become implicit partial repair, raced outcomes receive two independent transition proofs, and only genuinely fresh paired acknowledgment advances precomputed current state. No fallible guard, allocation, read or callback follows that fresh acknowledgment. Complete historical facts do not certify original atomic pair origin or human authorship.

Twelve added cases cover literal model/CID-bound bytes, later-save retry, both exact partial-retention directions, atomic stale-head/refusal rollback, exact count/byte and operation caps, late real cancellation/deadline, malformed inputs, same-handle/physical-replica owner isolation, immutable borrowed-template copying, exact/changed publication races, writer-entry format drift, and forged followup roots at lookup and raced replay. A complete source-deleted backup/restore re-prepares original inputs and retries without changing database bytes, witness or later heads. Existing native journal/index/recovery cases remain enabled.

The complete host suite passes **1,470 tests, zero failures**, across **107 summaries**, on **281 unchanged Rust/Cargo inputs and three frozen compatibility fixtures**. The twelve additions are the paired-session cases described above. Portable core/adapter suites pass **252/88 cases**, with no failures or ignores. All nine local format, strict workspace lint, portable suites/lint, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. The same fifteen top-level exclusions remain fourteen parent-invoked subprocess workers and the separately authorized native-vault test, not repeated. Cross-target compilation does not establish target-runtime or physical power-loss qualification. The first complete run exposed a pre-existing quiescent crash-worker lock race during concurrent test subprocess launches; the worker now uses the same bounded test-only busy retry as its parent discovery checks. Ten consecutive exchange-library runs pass with production lock refusal unchanged. The generic helper defines no new journal/workflow encoding, automatic migration, durable preparation log, editor consumption or semantic validation. Hosts still retain/reconstruct exact original input. Protected integration/rebase publication requires its existing guarded paths. No adapter was transferred, no hosted CI or native-vault test was requested, and historical benchmark artifacts remain unchanged; no new performance or platform-runtime claim is made.

### Shared whole-record decisions

Portable `adapter::merge` now supplies one conservative classification and exact whole-record selection kernel. Both complete native snapshot plans/candidates and delta plans/selections use it, including the existing integration and native-rebase consumers of delta selection. The adapter still establishes correspondence, groups native placement tables, decorates placement conflicts, checks edited keys/payloads and validates native candidate structure. Equal independent additions remain conflicts; present-empty values remain distinct from deletion. Explicit choices cannot silently replace automatic records. The core does not invent identity, schema, GUID mapping or field-level proposals.

The kernel borrows alternatives or accepts small handles without payload cloning, allocation or hashing. Its equality work remains bounded by the caller's model/operation admission; it does not meter arbitrary host `PartialEq` implementations. Public decisions are diagnostics, never model/publication evidence. Existing snapshot/delta hash domains, conflict IDs, serialized choice tags, workflow profiles, parent semantics, retry requests and rebase codecs remain unchanged. No route or default was removed, and no new persisted workflow format was introduced.

Three core cases include a fixed 64-cell absence/empty/two-value truth table, all explicit choices and their refusal on automatic rows, side symmetry, address-sensitive equality, and borrowed noncopy values with no comparison for independent additions. Two portable adapter cases compare complete and delta decisions across resource states and all native placement variants, reconstruct exact selected candidates and explicitly edited records, and retain source snapshots. Existing independent canonical vectors and guarded integration/rebase tests remain enabled. The complete host suite passes **1,475 tests, zero failures**, across **107 summaries**, on **283 unchanged Rust/Cargo inputs and three frozen compatibility fixtures**. The five additions are the three core and two adapter cases described above. Portable core/adapter suites pass **255/90 cases**, with no failures or ignores. All nine local format, strict workspace lint, portable suites/lint, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. The same fifteen top-level exclusions remain fourteen parent-invoked subprocess workers and the separately authorized native-vault test, not repeated. Cross-target compilation does not establish target-runtime or physical power-loss qualification. Historical benchmark artifacts remain unchanged; no new performance result is claimed, and no hosted job or native-vault operation ran.

At this shared-decision checkpoint, unified plan/candidate ownership, historical workflow normalization and one guarded integration/rebase driver remained unfinished. The migration/default decisions described in the adapter contract remain open; this extraction does not resolve them, move an adapter, add semantics, qualify new performance results or complete editor/network integration.

### Unified native candidate preparation

The two incremental native candidate preparers now use one row traversal, overlay/accounting path, request assembly and observer handoff. This serves native integration profiles 2/3/4 and both native rebase adapters. Borrowed compatibility policies retain their distinct validation maps, logical metadata allowances, original equality gates, request commitment domains and edited-choice hashing. They introduce no persisted profile, serialized token or writer default. Placement, header/journal checks, edited keys and native framing remain in the adapter; source and mapped-candidate cursors remain deliberately distinct.

Ordinary unchanged integration still creates its exact manifest-preserving model revision, while a genuine unchanged rebase still produces Empty for guarded Skip without a model request. All owner/base/health checks, pending leases and pre-write observer failures use the same path. Canonical request scratch is consumed before edited-choice hashing and observation. Core `draft::request_encoding_bound` now owns the portable conservative frame allowance; the adapter no longer duplicates that core codec's field widths. This length calculation does not validate input, widen limits or create publication evidence.

Compatibility vectors were recorded from the pre-consolidation handlers, including a replacement moved to a different native placement. They freeze canonical request hashes, both candidate commitment domains and normalized existing retention units. A cross-family test exhausts one shared ledger, refuses extra preparations, fails each observer, retries exact original candidates and verifies unchanged archive/control bytes and heads. Two portable core cases cover optional commitment frames, deletion versus present-empty bytes and the separation between a size allowance and actual request validation. Existing exact cap, raw/full-candidate, rebase Empty, borrowed observation and failure cases remain enabled. The complete host suite passes **1,479 tests, zero failures**, across **107 summaries**, on **284 unchanged Rust/Cargo inputs and three frozen compatibility fixtures**. The four additions are the two native compatibility/cross-family cases and two portable core cases described above. Portable core/adapter suites pass **257/90 cases**, with no failures or ignores. All nine local format, strict workspace lint, portable suites/lint, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. The same fifteen top-level exclusions remain fourteen parent-invoked subprocess workers and the separately authorized native-vault test, not repeated. Cross-target compilation does not establish target-runtime or physical power-loss qualification. No new benchmark, hosted job or native-vault operation ran; historical benchmark artifacts remain unchanged.

At this native consolidation checkpoint, the generic contract-based plan/candidate owner and one workflow/replay driver remained unfinished. Complete-snapshot profile 1, existing workspace histories, both decision codecs and their guarded publication paths remain available. No migration, route removal, adapter transfer or semantic validation is implied by this internal consolidation.

### Preflighted generic record comparison

`NativeRecordSnapshot::visit_record_changes` compares exact generic records after each endpoint's complete opening validation. Both snapshots must belong to the same live repository handle and retain the identical declaration and captured format capabilities. No adapter identity mapping is inferred. Changes carry borrowed binary namespace/key/value bytes and projected core BLOB commitments, with absence distinct from present-empty bytes. The comparison checks the complete decoded address and commitment before invoking an observer; it does not load unchanged large values.

The portable tree walk now gates every task. Native change visits also gate revision/provider hashes before reading and verifying objects, allowing one caller-owned operation context to account cumulatively for structural work, payload reads/decoding, cancellation and deadline across successive comparisons. Native provider gates conservatively allow the largest supported structural object even for a malformed node link, preserving historical provider/error ordering. Legacy ID-only visitors use the same walk without changing their emitted order or counters. Structural task storage remains separately bounded by `ChangeLimits`; operation staging measures this layer's payload buffers and caller staging, not provider caches or process RSS.

An observer sees provisional data until the entire call succeeds. Success and refusal release only the comparison's own payload reservations, preserving caller staging. Replacing the context refuses; cancellation or clock expiry after an observer cannot certify a completed comparison. This read-only boundary adds no writer, persisted profile, model proof or semantic validation. It is valid for representation diagnostics on opaque records but does not authorize automatic per-chunk merge. Previously checked, identity-skipped interiors are not physically reread for new corruption evidence.

Eight added regression cases cover legacy change/counter/provider-read equivalence, refusal before first reads and equal-tree skips, literal binary/empty/deleted record deltas without loading unchanged large values, exact cumulative operation caps, preservation of caller staging, callback/context refusal, cancellation/deadline and foreign endpoint/declaration rejection. Read-only cases verify unchanged database, witness and model head. The complete host suite passes **1,487 tests, zero failures**, across **107 summaries**, on **286 unchanged Rust/Cargo inputs and three frozen compatibility fixtures**. Portable core/adapter suites pass **259/90 cases**, with no failures or ignores. All nine local format, strict workspace lint, portable suites/lint, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. The fifteen top-level exclusions remain fourteen parent-invoked subprocess workers and the separately authorized native-vault test, not repeated. Cross-target compilation is not target-runtime or physical power-loss qualification. Historical benchmark artifacts remain unchanged; no new performance result, hosted job or native-vault operation is claimed.

At this comparison checkpoint, the generic contract-based plan/candidate owner and unified guarded integration/rebase driver remained unfinished. Existing projections, workspace codecs, writer defaults and reference/validation coverage remain unchanged; no adapter transfer or history migration occurs.

### Checked generic record merge plans

`RecordEditSession::plan_merge` now owns a bounded complete union of base-to-ours and base-to-theirs changes for new contract-managed, identity-bearing structured models. It borrows the actual session's current snapshot and the explicit checked base/alternate snapshots rather than copying a revision cursor. Endpoints must use the same physical repository handle, exact declaration and full captured capabilities. The base is explicit input; this helper does not infer or prove a common ancestor.

Only affected addresses and three exact projected BLOB commitments are retained, without copying payload inventories. Unchanged-side alternatives follow from both completed deltas. The common whole-record classifier reports automatic changes relative to ours and explicit edit/edit, edit/delete and concurrent-add conflicts, including equal-content concurrent additions. Full decoded addresses and base commitments must agree. The host supplies identity/lineage; reusable IDs retain their ambiguity, and results remain semantically unvalidated with no dependency, permanent-birth or shared-admission claim. Opaque exact-file and representation-only declarations are refused by this record planner, preserving their separate whole-artifact policy.

Both endpoint walks share one operation context for structural/hash work and repeated payload decoding. Affected-record, retained-plan and per-pass tree limits remain separate. Retained reservations grow atomically before address copies within the existing session's shared lifetime pool, while per-operation staging is released on success or refusal without resetting cumulative work or caller staging. Fresh contexts cannot reset retained count/bytes. Corrupt changed data retires the owner; captured-format drift also retires existing plans, without prematurely releasing their live reservations. Borrowed diagnostic visits check context continuity and final readiness, with cancellation/deadline checks before and after repository readiness work; summaries do not mint model/publication proof.

Eleven added cases cover the independent literal full-model conflict oracle, exact plan/operation/pending limits, fresh-context retention, empty plans and reusable-identity limits, incompatible inputs, observer refusal/context replacement, midpoint and final-check cancellation/deadline cleanup, missing changed data, sticky format retirement, source-deleted backup/restore reconstruction, and atomic shared lease growth/drop. Read-only cases compare database/witness bytes and model heads. Review tightened readiness checks before and after repository work; complete qualification was rerun on the final sources. The complete host suite passes **1,498 tests, zero failures**, across **107 summaries**, on **288 unchanged Rust/Cargo inputs and three frozen compatibility fixtures**. Portable core/adapter suites pass **259/90 cases**, with no failures or ignores. All nine local format, strict workspace lint, portable suites/lint, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. The same fifteen top-level exclusions remain fourteen parent-invoked subprocess workers and the separately authorized native-vault test, not repeated. Cross-target compilation is not target-runtime or physical power-loss qualification. Historical benchmark artifacts remain unchanged; no new performance measurement, hosted job or native-vault operation ran.

At the record-plan checkpoint, the generic candidate preparer, durable workflow encoding, unified guarded integration/rebase driver and legacy-reader routing remained unfinished. This helper introduces no writer, serialized plan/decision profile, automatic migration or new default. Retained projection-1 views keep their original interpretation; no missing historical declaration is synthesized, no legacy route is removed, and no adapter is transferred. Host GUID/schema production, editor integration and qualified model validation remain separate work.

### Exact generic record merge candidates

`RecordMergePlan::prepare_candidate` now builds an immutable, privately owned result from the checked generic plan. A Rust request binds the actual project, exact declaration and three endpoint revisions. The complete conflict choice set is mandatory: base/ours/theirs/delete or an explicit complete edited payload. Duplicate, unknown, missing and automatic-row resolutions refuse. No field-merge algorithm is invoked and no persisted generic decision/workspace profile is introduced.

Selected existing envelopes are loaded through bounded native pre-hash reads, matched to the exact BLOB commitment and full decoded address, and retained without re-encoding. Edited payloads use the existing generic projection codec with captured/current per-field and core limits. Exact whole-record selections equal to ours are omitted, including edited no-ops. Missing and present-empty data stay distinct. The private result contains only changed envelopes and deletion addresses, the original request/context and independently computed whole-model totals; unchanged large values are not loaded. It remains semantically unvalidated and establishes no ancestry, permanent-birth, dependency or shared-admission proof.

Candidate metadata, addresses and payloads consume one shared lifetime lease before retained adoption. Input/output, record/work and transient staging limits remain cumulative per caller context; output includes retained copied frames, addresses and request strings. Failure and success release only this operation's staging, while retained count/bytes survive fresh contexts and plan/session destruction. Resulting model count/byte growth must fit the original session's captured limits. Borrowed same-owner inspection counts deletions against record/address bounds, rejects context replacement and late cancellation/deadline, checks captured-format readiness, and never rewinds a session after later edits. Candidate summaries remain diagnostics, not publication evidence.

Eleven added cases cover independent complete-model oracles for all existing whole-record alternatives and edited values, exact endpoint/choice-set binding, all cumulative operation axes and candidate limits, empty/edited no-ops, copied inputs and retained ownership after plan/session destruction, late observer/preparation cancellation and deadlines, missing source data, deletion inspection limits, captured whole-model growth bounds and historical inspection without cursor rewind followed by format retirement. Read-only paths compare database/witness bytes and model heads. The complete host suite passes **1,509 tests, zero failures**, across **107 summaries**, on **290 unchanged Rust/Cargo inputs and three frozen compatibility fixtures**. Portable core/adapter suites pass **259/90 cases**, with no failures or ignores. All nine local format, strict workspace lint, portable suites/lint, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. The same fifteen top-level exclusions remain fourteen parent-invoked subprocess workers and the separately authorized native-vault test, not repeated. Cross-target compilation does not qualify another platform's runtime or physical power-loss behavior. Historical benchmark artifacts remain unchanged; no new performance measurement, hosted job or native-vault operation ran.

Empty results remain explicit candidates. They are not ordinary valid nonempty draft edits; the guarded workflow must retain integration parents or choose genuine rebase Skip under its own policy. This step provides no writer, ordinary prepared-batch conversion, automatic publication, durable workspace codec, legacy migration or new CLI default. Generic guarded workflow completion, legacy-reader routing and unified rebase still require consolidation. Historical handlers and receipts remain unchanged; host GUID/schema production, semantic validation, field proposals and editor consumption remain separate work.

### Shared atomic integration completion

All four historical integration families now use the core `SessionOwner` services for exact retained model/completion facts and atomic publication. Profiles 1/2 keep one model parent, including manifest-only unchanged results; profiles 3/4 retain both merge parents. Native model interpretation, decision/workspace codecs, public wrappers, transactions, original limits and explicit unvalidated opt-in remain adapter-owned. Profile 1 preserves its history checks and writer entry even on retries; the other handlers preserve their retained-first lookup before fresh history-room guards. No persisted profile, reader or default is added or removed. Full-snapshot profile 1 still materializes complete native snapshots.

Both adapter codecs finish serialization and size admission before writer entry. `FixedRevisionFollowup` supports binary-32 slots and host-built hexadecimal-CID probes: bounded shape/equality admission accepts exactly one zero-to-ff 64-byte window and normalizes both frames. Unrelated zero runs are not interpreted. Only the checked fixed-width stamp runs as the completion callback inside the native writer, alongside bounded core encoding/storage work. Fresh success has no subsequent fallible read, validation, callback or cursor update.

Independent model and completion verification ceilings preserve the original host checks while repository limits bound the combined pair. Caller limit refusal leaves a healthy owner usable; completion builder errors preserve their host type outside the writer. Exact retained and raced outcomes receive independent transition proofs and do not move later heads. Either partial direction refuses publication without implicit repair. Fresh writes retain full captured format, branch CAS and, for DAG merges, actual selected-parent proof. These are storage facts, not proof of original atomic origin, human authorship or model semantics.

Raw history scopes can read exact retained facts after branch-name deletion without recreating references or granting model, freshness or branch-existence proof. Strict session capture still requires a live branch; actual fresh writers still enforce branch/CAS guards. Existing native cursors and evidence remain authoritative rather than acquiring a second cursor from the storage owner.

Four compatibility cases freeze model CID, completion CID and canonical backup digest captured from the original handlers before consolidation, including unchanged and changed linear results. Eleven core cases cover exact stamping, malformed/ambiguous probes, separate verifier ceilings, binary/hex pairs, retained and raced outcomes, partial-pair refusal, completion-CAS rollback, foreign/stale proof refusal, host errors, history without a live name, missing retained data and source-deleted restore. Existing complete native-model, parent-edge, edited-placement, quota and restore oracles remain enabled.

### Generic atomic model/completion facade

`RecordEditSession::prepare_merge_pair` now consumes the privately checked generic merge candidate and retains a validated host completion template with one binary-32 revision slot. Actual owner association, explicit DAG capability, distinct endpoint revisions, combined writer bounds, template shape and slot bounds are checked before publication. Result buffers and the original lifetime lease move into a private merge request without payload copies; a separate shared-pool reservation covers completion copies, parent metadata and conservative encoding scratch. Cumulative input/output/work and temporary staging limits govern preparation, with late cancellation/deadline checks and cleanup of consumed ownership on refusal.

`retained_merge_pair_receipt` verifies original exact model/completion facts before current-cursor and fresh-parent guards. Model-only history refuses; completion-only history cannot be repaired by a fresh paired attempt. `commit_merge_pair` requires explicit unvalidated local opt-in. A miss checks the current private revision and verifies complete selected-parent closure under independent graph/maintenance budgets before calling the shared atomic storage service. This explicit storage phase has no preparation-clock preemption and may read full models. Inherited parent evidence does not reverify unread immutable bytes against physical damage after that observation.

Genuinely fresh durable ACK adopts only precomputed revision/totals, without further reads, validation, callbacks, allocations or fallible locks. Historical and raced receipts never move the cached cursor or later branch heads. Empty record changes with distinct revisions preserve both actual parents through a new merge revision; they cannot silently become a single-parent no-op or rebase Skip. The result remains semantically unvalidated and does not establish application identity, dependencies, authenticated authorship or shared admission.

The twelve generic facade cases cover the independent full-model/literal-completion oracle, both actual parents, later-head replay without rewind, explicit opt-in and parent-budget/pre-writer refusal, completion-CAS rollback and retry, both partial directions without repair, exact/changed/format publication races, exact preparation/pending caps, malformed/foreign/no-DAG input, late cancellation/deadline cleanup, lease lifetime after owner destruction, unchanged-record merges, missing unchanged parent data and source-deleted backup/restore with original-input reconstruction.

The completion frame is ordinary host-owned LocalDraft data. Hosts retain/reconstruct original inputs and define frame interpretation, restart/discovery and editor consumption. Protected workflow state still requires its own guarded API; this facade adds no durable generic workspace/decision format, recovery queue, legacy migration or CLI-default change. Typed generic orchestration, historical-reader normalization and unified rebase remain unfinished. The local WebUI includes loaded-branch filtering and unattributed comments on open local reviews. Network editing, shared collaboration and cross-application interoperability remain deferred beyond this goal.

### Shared historical native replay

Both historical native rebase facades now delegate their guarded replay lifecycle to one private driver inside the adapter. Public profile-specific session, prepared-step, retained-choice and outcome types remain distinct wrappers; only private representation changes. The driver owns opening, checkpoint/association guards, shared pending leases, retained context introduction, historical source reopening, indexed candidate staging and atomic Apply/Skip. Source and mapped-candidate revisions remain deliberately distinct. Codecs, choice validation, edited payloads and their original staging formulas remain compatibility policies, with no new persisted profile or default. Only prevalidated infallible cursor/index handoffs follow acknowledgment; uncertain storage retires the native owner.

Two new compatibility cases freeze decision/model/completion CIDs and complete backup digests captured from both original handlers before extraction. Each checks genuine Skip and Applied results. Existing independent full-model, edited-placement, partial-decision, quota, foreign/stale-context, historical-retry, indexed-candidate, cancellation, restore and CLI cases remain enabled. This native driver is an adapter implementation detail. The core-owned W-01 codec and typed LinearReplay lifecycle are available to contract-managed structured records through `RecordEditSession::open_merge`/`plan_merge`, `Repository::prepare_workflow_candidate` and `RecordEditSession::advance_workflow_replay`; these APIs do not inspect BIMopen fields. Adapter import/export and host-facing routes remain adapter work, and historical-reader normalization remains unfinished. No identity/schema mapping, semantic validation, adapter transfer or new performance measurement is introduced.

### Pinned historical integration readers

`workflow::history::inspect` captures one live head; `inspect_at` selects an explicit retained workspace revision. Four fixed state-key probes discover the existing integration family and route to its original typed validator. Missing, ambiguous, misplaced, unknown or oversized state refuses. Original native placement groups, plan/conflict commitment domains, edited bytes and single/two-parent policies retain their meaning. No generic declaration is synthesized and typed output is not preparation/publication evidence.

Cold native inspectors now carry the initially selected revision through metadata, baseline, plan and history validation, rather than rereading a later live head. A corrupted current workspace head cannot retarget an explicit historical observation. Original target-branch availability requirements and reader quota scopes remain; discovery adds at most four point probes and 64 KiB of returned state bytes outside old audit counters. Captured full repository capabilities are checked again before returning. CLI modes/defaults, writers, stored bytes and semantic-validation absence remain unchanged.

Four added cases cover all four families against original typed observations and an independent complete-model result oracle, Active/resolved/finalized historical reads after head changes, malformed/ambiguous/unknown/oversized states, selected-reader native/history/workspace limits, wrong context and missing revisions, and independent source-deleted backup/restore. Database and storage-witness images remain unchanged across reads/refusals. Existing frozen compatibility vectors remain enabled. This is initial explicit legacy integration routing; complete historical normalization and the contract-managed workflow/replay binding remain unfinished. No new performance measurement is claimed.

### Pinned historical native replay readers

`workflow::history::inspect_rebase_at` reuses the core's guarded
checkpoint preparation and selects native adapter 1 or 2 from the
audited historical plan. It reports Active, Ready and Cancelled states
without consulting live branch heads. A current Active choice frame
passes the original codec's bounded borrowed preflight and the same
context binding used by the replay driver. Its exact original bytes,
including edited values, remain borrowed from the guarded read result.
The caller supplies the history limits and a choice count ceiling.
The report exposes read-only data. Native candidate validation still
requires the existing replay preparation.

The historical replay checkpoint passed all nine local checks on 328
Rust/Cargo inputs and three frozen compatibility fixtures. Linux passed
1,597 tests with zero failures. The 20 direct exclusions are 19
parent-invoked subprocess workers and the separate native vault test.
Extended tests cover exact old checkpoint reads after Apply and Skip,
unchanged archival bytes and storage witnesses, malformed frames and
context commitments, unsupported format tuples, choice and history
limits, cancellation and edited bytes after source-deleted restore.
Portable core and adapter passed 272 and 90 tests. Windows GNU lint and
compilation, Android ARM64 compilation and portable WebAssembly
compilation passed.

The guarded point reader also supports Published checkpoints. A bounded
lookup selects the retained event by the transaction in the committed
state. The same pinned audit verifies the event namespace and canonical
bytes, the Ready prefix, exact state/publication changes, and the
completion transaction and guarded request fingerprint. The selected
closure includes the published checkpoint, its recorded models and
additional Present guard revisions. The reader accepts all four
reference-event storage roles and does not consult current branch
heads. The ordinary guarded writer preparation still rejects Published
checkpoints. The adapter returns the original event and state without
changing the format, default commands or publication rules.

The recovered AGPL source checkpoint passed all nine local checks on
328 Rust/Cargo inputs and three compatibility fixtures. Linux passed
1,598 tests with zero failures. The 20 direct exclusions were 19
parent-invoked subprocess workers and the separate native vault test.
Portable core and adapter passed 272 and 90 tests. Windows GNU lint and
compilation, Android ARM64 compilation, and portable WebAssembly
compilation passed. The run verifies published checkpoints after branch
movement and source-deleted restore, and rejects missing or altered
events and missing receipts. It did not remeasure the archived binaries.

### Generic record-merge measurement runner

The [generic scale example](../crates/bimv-core/examples/generic_record_merge_scale.rs) measures the contract-managed structured-record path separately from older native-adapter measurements. Its synthetic model has namespaced numeric keys, declared reusable lineage-scoped identity and 32-byte nonempty values. Two endpoints produce six affected addresses, one explicit edited conflict and five actual result changes, including deletion, addition and a present empty value. This supplies no real building geometry, host identity/schema, references, editor feed or semantic validator.

The runner separates full fixture import, independent base verification, complete endpoint/session openings, sparse plan/candidate/pair preparation, publication with complete selected-parent closure, exact retained retry, independent full-result verification and complete repository verification. Literal address/envelope framing and complete expected-byte/occupancy checks form the model oracle independently of the production adapter codec/selection. It checks both actual model parents, the literal completion frame, unchanged storage generation on retry and release of the shared pending leases. The default-operation probe retains raised repository writer limits and must be reported with that scope, rather than described as an untouched-default end-to-end run.

A 16-record release smoke case and four serial release cases at 100k, 500k, 1M and 10M records pass those checks. The [new report](BENCHMARKS.md#generic-structured-record-merge-under-concurrent-host-builds-2026-10-29) records the immutable signed source/executable and explicitly contended host conditions: multiple concurrent builds were reported, so these are functional qualification and timing/RSS observations under load, not isolated performance qualification. The agent launched no other heavy build/test during the native cases. Whole-process memory/elapsed include fixtures, caches, full oracles, the default-operation probe and verification; sparse logical preparation counters are not process RSS or end-to-end costs. Prior raw reports remain unchanged. This ordinary LocalDraft pair measurement does not implement the accepted W-01 A persistent workflow.

The complete host suite passes **1,542 tests, zero failures**, across **108 summaries**, on **299 unchanged Rust/Cargo inputs and three frozen compatibility fixtures**. Portable core/adapter suites pass **259/90 cases**, with no failures or ignores. All nine local format, strict workspace lint, portable suites/lint, Windows GNU strict all-target lint, Android ARM64, portable WebAssembly and complete-host gates pass. The same fifteen top-level exclusions remain fourteen parent-invoked subprocess workers and the separately authorized native-vault test, not repeated. Cross-target compilation remains separate from target-runtime and physical power-loss qualification. Prior raw benchmark reports remain unchanged; the new contended generic-record report is separate. No hosted job or native-vault operation ran.

The portable W-01 schema now gives Integration and LinearReplay one
canonical envelope for selected inputs, declaration-bound context and
whole-record choices. Borrowed decoding bounds input, metadata, record and
work costs. Plan binding checks the exact selected-input digest, original
source range, operation kind and branch roles. Choices bind that plan,
the original and mapped endpoints, and the decision's introduction
predecessor. This is portable data admission with independent byte and
digest vectors. Typed integration and replay states now check completion,
cancellation, publication readiness and exact mapping advancement in the
portable layer. The canonical choice-set digest preserves exact bytes and
ordering, and the replay digest commits to the ordered mapping prefix.
Protected native workspace history, complete conflict-set checks and atomic
workflow publication remain to be bound to the existing guarded engine. Historical encodings
and creation defaults continue through their existing routes.

The W-01 data checkpoint passed all nine local checks on 302 Rust/Cargo
inputs and three frozen compatibility fixtures. The Linux workspace suite
passed **1,550 tests** with zero failures, including eight workflow tests.
The 15 direct exclusions were 14 workers invoked by parent tests and the
separately authorized vault test. The portable core and adapter suites passed
267 and 90 tests, respectively. Windows, Android and WebAssembly checks
covered compilation and, where applicable, lint. Runtime evidence is Linux.

The lifecycle checkpoint passed the nine local checks on 305 Rust/Cargo
inputs and three frozen compatibility fixtures. The Linux workspace suite
passed **1,555 tests** with zero failures and the same 15 direct exclusions.
The portable core and adapter suites passed 272 and 90 tests. Five new tests
exercise lifecycle vectors, terminal and forged-state refusal, and exact
choice-set and mapping order. Cross-target checks cover Windows GNU lint
and compilation, Android ARM64 compilation and portable WebAssembly
compilation. Runtime evidence remains Linux.

The native W-01 start-preparation path now verifies exact create-time refs,
project and local format in a single pinned read. It checks a common
ancestor across both integration parents, or each selected direct linear
replay edge. Each selected root must contain the same exact identity-bearing
structured declaration. A bounded path lookup avoids enumerating model
payloads at this stage. The result is tied to the repository handle and
rechecks exact format and heads before use. Protected workspace history,
complete model/conflict proofs and atomic writing remain separate steps.

The native start checkpoint passed all nine local checks on 307 Rust/Cargo
inputs and three frozen compatibility fixtures. Linux passed **1,560 tests**
with zero failures and the same 15 direct exclusions. Five native tests
cover exact declarations, all-parent ancestry, linear range edges, storage
corruption, role guards and operation limits. Portable core and adapter
results were 272 and 90 passing tests. Windows GNU lint and compilation,
Android ARM64 compilation and portable WebAssembly compilation passed.

W-01 guarded genesis now writes the exact context, inputs and derived
initial state as one native workspace revision. Replay creates both
candidate and archive in the same guarded transaction. Fresh preparation
checks the selected model closure before acquiring the writer. An exact
read-only receipt lookup works after reopen and independently reconstructs
the canonical genesis tree and all retained bytes. A raced receipt uses
the same reconstruction inside the pinned writer. This delivers creation
and exact retry. Protected history updates, complete conflict verification
and atomic model completion are subsequent checkpoints.

The guarded genesis checkpoint passed all nine local checks on 309 Rust/Cargo
inputs and three frozen compatibility fixtures. Linux passed **1,566 tests**
with zero failures. The 16 direct exclusions include 15 subprocess workers
invoked by parent tests and the separate native vault test. The six added
tests cover atomic refs, retry after reopen and source-deleted restore,
retained race and corruption, quota rollback and process exits at three
commit boundaries. Portable core and adapter passed 272 and 90 tests.
Windows GNU lint and compilation, Android ARM64 compilation and portable
WebAssembly compilation passed.

The native W-01 workspace reader checks the exact guarded genesis and
every supported choice revision back to it in one pinned read. Protected
choice saves bind the same-handle merge plan, exact raw conflict address,
original introduction and live refs. Retained lookup reconstructs the
single-row transition independently after reopen or a competing commit.
Each save audits the selected prefix. The workspace path records individual
choices and preserves their introductions for candidate preparation.

The guarded choice checkpoint passed all nine local checks on 311 Rust/Cargo
inputs and three frozen compatibility fixtures. Linux passed **1,570 tests**
with zero failures and 16 direct exclusions. Four added tests cover saved
and replaced choices, retained lookup after reopen and source-deleted
restore, replay branch binding, workspace bounds and rejection of a forged
extra tree change. Portable core and adapter passed 272 and 90 tests.
Windows GNU lint and compilation, Android ARM64 compilation and portable
WebAssembly compilation passed.

The native W-01 candidate path now resolves the complete conflict set from
retained workspace choices. It verifies each expected raw address and step,
orders choices for the canonical digest and uses borrowed edited bytes with
the existing generic candidate engine. The prepared result retains the
model session lease and binds the selected checkpoint, including historical
checkpoints and exact empty replay candidates. Atomic model completion and
replay progression remain subsequent steps.

The choice-bound candidate checkpoint passed all nine local checks on
313 Rust/Cargo inputs and three frozen compatibility fixtures. Linux passed
**1,572 tests** with zero failures and 16 direct exclusions. The two added
tests cover incomplete choices, candidate limits and lease cleanup, the
exact digest and record delta, historical replacement, and a checked empty
replay candidate. Portable core and adapter passed 272 and 90 tests.
Windows GNU lint and compilation, Android ARM64 compilation and portable
WebAssembly compilation passed.

The native W-01 Integration path now commits the exact choice-bound
candidate and its terminal workspace state in one protected transaction.
It keeps both ordered model parents for zero-delta outcomes. A fresh
publication checks complete selected-parent evidence, the active workspace
and all captured refs. Both receipts are required for an exact historical
retry. The retry reconstructs the model and workspace transitions and never
rewinds the model owner. An exact workspace inspection also checks the
terminal state, receipt bindings and ordered model parents. The result
remains explicitly semantically unvalidated. Native LinearReplay Apply/Skip,
cursor advancement and final publication remain separate work.

The Integration completion checkpoint passed all nine local checks on 315
Rust/Cargo inputs and three frozen compatibility fixtures. Linux passed
**1,577 tests** with zero failures. The 17 direct exclusions include 16
subprocess workers invoked by parent tests and the separate native vault
test. The five added tests cover exact model bytes, ordered parents with
zero changes, a stale source ref, a raced pair, refusal of either partial
receipt, and exact recovery across three process-exit boundaries. Portable
core and adapter passed 272 and 90 tests. Windows GNU lint and compilation,
Android ARM64 compilation and portable WebAssembly compilation passed.

The native W-01 LinearReplay path now audits workflow events in forward
order after a bounded walk to the selected genesis. It derives each step
from the original endpoints and the last verified mapped tip. A fresh
Apply commits the exact model, mapping and next state together. A Skip
requires an exact empty candidate and commits the mapping and state
without adding a model revision. Choices remain in the history and apply
only to their own step. The owner advances only on a fresh durable model
acknowledgement. Exact historical Apply/Skip retries and competing
receipts use independent pinned verification. Final publication and
cancellation remain separate operations.

The LinearReplay checkpoint passed all nine local checks on 318 Rust/Cargo
inputs and three frozen compatibility fixtures. Linux passed **1,581
tests** with zero failures. The 18 direct exclusions include 17 subprocess
workers invoked by parent tests and the separate native vault test. Four
new tests cover three successive steps, repeated conflict addresses,
exact model bytes, retained and raced Apply/Skip, stale guards, both
partial receipt directions, source-deleted restore and recovery from
three process-exit boundaries. Portable core and adapter passed 272 and
90 tests. Windows GNU lint and compilation, Android ARM64 compilation
and portable WebAssembly compilation passed. This checkpoint adds no
large-model replay measurements.

The guarded W-01 Ready publication writes the source ref, exact reference
event and terminal workspace in one protected transaction. It retains the
original tip in the archive. An exact retry verifies both rows and
independently reconstructs the completion, even after the live refs
advance. The complete verifier routes from the event's exact genesis to
the historical or W-01 audit in the same pinned snapshot, sharing the
aggregate typed bounds across both paths. W-01 verifies the original
linear chain and model declaration bindings. Backup, restore, and offline
intake validate retained events without applying them. A missing event
after an out-of-band table modification is detected by the Published
workspace inspection and the exact publication retry. The global event
sweep starts from retained rows.

The Ready publication checkpoint passed all nine local checks on 320
Rust/Cargo inputs and three frozen compatibility fixtures. Linux passed
**1,586 tests** with zero failures. The 19 direct exclusions include 18
subprocess workers invoked by parent tests and the separate native vault
test. Five added tests cover every live ref guard, both partial receipt
directions, a coherently encoded event with the wrong input binding, exact
raced and historical receipts, independent backup and restore, offline
intake, and recovery from three process-exit boundaries. Portable core
and adapter passed 272 and 90 tests. Windows GNU lint and compilation,
Android ARM64 compilation and portable WebAssembly compilation passed.
This checkpoint adds no scale measurements.

Native W-01 cancellation now writes a single guarded terminal workspace
revision from Active Integration or Active/Ready LinearReplay. It shares
the exact request and tree verification with choice and completion
handling. Fresh cancellation checks the original workspace head inside
the writer. Model refs and prior choices and mappings remain available
through the retained history. Historical and raced receipts are verified
against the original workspace predecessor, and a terminal checkpoint
refuses further workflow transitions.

The cancellation checkpoint passed all nine local checks on 322 Rust/Cargo
inputs and three frozen compatibility fixtures. Linux passed **1,591
tests** with zero failures. The 20 direct exclusions include 19 subprocess
workers invoked by parent tests and the separate native vault test. Five
added tests cover both workflow kinds, Active and Ready replay, moved
model refs and stale workspace guards, exact raced and historical
receipts, rejection of an additional forged row, independent restore
and recovery from three process-exit boundaries. Portable core and
adapter passed 272 and 90 tests. Windows GNU lint and compilation,
Android ARM64 compilation and portable WebAssembly compilation passed.

The [structured workflow CLI](STRUCTURED-WORKFLOW-CLI.md) now connects
the W-01 lifecycle to an explicit `bimv workflow` route. Start accepts
bounded canonical Context and Inputs files. Status and conflicts use the
audited branch roles and exact model endpoints. Conflict output uses
bounded hexadecimal address samples and distinguishes retained decisions.
Resolve, finish, publish and cancel call the guarded native APIs with
explicit immutable checkpoints and transaction IDs. Each invocation
reopens its exact inputs and retains local draft attribution. The
existing native projection and historical commands keep their routing.

The structured CLI checkpoint passed all nine local checks on 325
Rust/Cargo inputs and three frozen compatibility fixtures. Linux passed
**1,594 tests** with zero failures. The 20 direct exclusions include 19
subprocess workers invoked by parent tests and the separate native vault
test. Three added CLI tests cover bounded input, exact cancellation,
binary conflict addresses, retained-choice counts, empty edited values,
DAG merge parents, source-deleted backup/restore, replay Apply/Skip,
publication and exact retries across separate invocations. Portable core
and adapter passed 272 and 90 tests. Windows GNU lint and compilation,
Android ARM64 compilation and portable WebAssembly compilation passed.
This checkpoint adds no large-model CLI timings.

The later [W-01 CLI Integration benchmark](BENCHMARKS.md#structured-workflow-cli-integration-2026-11-09)
exercises that exact signed executable on copied, independently verified
synthetic models from 100k to 10M records. All four explicit-limit cases
passed full byte/address and repository checks and exact retry. Default
conflict listing refused at the adapter work ceiling in each case. At
10M, conflict listing took 399.321 seconds and fresh finish took 655.965
seconds. Terminal status took 12.575 milliseconds under its narrower
workspace verification scope. The fixture reused the already stored
result tree. Replay scale, real models and controlled performance
qualification remain open.

The structured CLI now opens the three exact endpoints in one pinned
read before planning. An in-call cache retains summaries of subtrees
with at least 128 records, using at most 32,768 slots and the caller's
available staging allowance. A reused subtree checks its full identity,
key bounds, heap placement and depth. All model occurrences contribute
their original logical record, input and metadata charges. A cache miss
hashes and decodes the complete stored subtree. Tight staging can disable
the cache while preserving the complete checks. The existing writer,
parent-closure proof and exact receipt verification use the same inputs.

The shared opening checkpoint passed all nine local checks on 327
Rust/Cargo inputs and three frozen compatibility fixtures. Linux passed
**1,597 tests** with zero failures and 20 documented direct exclusions.
Three added tests compare exact snapshot summaries and logical charges,
verify less than two-thirds of the separate-opening work on a sparse
fixture with more than 4,000 records, exercise uncached fallback and
one-below limits, and reject corrupted unchanged bytes and an invalid
reused-subtree placement. Portable core and adapter passed 272 and 90
tests. Windows GNU lint and compilation, Android ARM64 compilation and
portable WebAssembly compilation passed. The later
[paired CLI benchmark](BENCHMARKS.md#shared-structured-workflow-opening-2026-11-09)
compares exact historical conflicts and retained finish retries against
the previous release on identical synthetic repositories. At 10M,
conflict listing went from 427.288 to 96.437 seconds,
and the retained retry went from 345.005 to 99.456 seconds.
The comparison uses explicit limits and a single observation per
binary, size and phase on a host with uncontrolled load.

### Compact integrity verification scratch

Selected-parent preparation and complete repository verification now
keep active structural objects in memory. Each active object owns a
pending finish item under the existing work limit. A repeated active
object still signals a dependency cycle. The temporary database
retains completed summaries only. Verified blobs and revisions use
one-byte kind markers. Node summaries keep their key bounds and
height in a fixed-width encoding.

The walk checks each referenced blob's exact kind before finishing its
node. It preserves object counts and bytes, content hashes, project
and transaction checks, and child ordering, priority and height
checks. These summaries are private to the pinned verification pass.
The model objects, workspace records and publication protocol keep
their existing formats.

All nine local qualification checks passed on 328 Rust/Cargo inputs
and three compatibility fixtures. Linux passed 1,599 tests with zero
failures. The 20 direct exclusions were 19 parent-invoked subprocess
workers and the separate native vault test. The portable core and
adapter suites passed 272 and 90 tests. Windows GNU lint and
compilation, Android ARM64 compilation, and portable WebAssembly
compilation passed.

The [selected-parent benchmark](BENCHMARKS.md#selected-merge-parent-verification-scratch-2026-11-10)
compares both signed implementations at 100k, 500k, 1M and 10M on
identical synthetic model parents and explicit limits. Both builds
produce the same complete reports at every size. At 10M, the probe
measured 468.038 and 488.091 seconds for the
baseline and compact verifier, respectively. Each comparison uses
one serial observation per build and size with uncontrolled host load.

### Incremental local replica pull

`bimv exchange pull` receives one exact source branch head. It
walks missing native objects and their receipts, compares shared
object bytes, and verifies the resulting selected closure with the
existing integrity walker over the provisional writer tables.
Objects, receipts and `received/closure/<revision>` publish in one
native transaction. An exact repeat for the selected source head
avoids a second durable write. See [incremental local pull](OFFLINE-EXCHANGE.md#incremental-local-pull)
for profile and dependency boundaries.

The pull tests exercise shared-subtree reuse, ordered merge parents,
an unchanged destination model head, exact retry, source-head and
budget refusal, transaction collisions and rollback after a corrupted
payload reaches the provisional writer.

For an event-enabled source, `exchange pull --model-only` and
`exchange export-delta --model-only` explicitly select model history.
Local pull retains the sparse frontier and checks the source event
namespace during final destination closure verification. Portable export
checks the namespace in its selected source closures. The existing
delta and transfer formats apply. A published rebase fixture exercises a
subsequent model edit, a portable offer, resumable receipt and an
unchanged destination branch. The same target then imports a
full-history archive and verifies the retained reference event and
workspace evidence while keeping both the local and received heads.
The focused pull, delta, transfer and event lifecycle suites pass 36
tests on Linux. Strict lint and CLI compile checks for Windows GNU
and Android ARM64 pass.

### Portable incremental bundles

`bimv exchange export-delta` and `bimv exchange import-delta`
move a selected native closure through a file using a prerequisite
revision. They share the same closure verifier as local pull.
Both endpoints use ordered temporary indexes to compute the exact
difference. Import validates the artifact's ordered object set
against the verified closures and atomically retains it as
`received/closure/<revision>`. Revision receipts are reconstructed
from verified canonical revision fields. The local CLI test
covers deterministic export, missing prerequisites, checksum
refusal and rollback, omission even when the head is already
present, and unchanged local heads and retry. See
[portable incremental bundles](OFFLINE-EXCHANGE.md#portable-incremental-bundles)
for the format and supported scope.

### Selected reference-event evidence

The [event capsule commands](OFFLINE-EXCHANGE.md#transfer-a-retained-reference-event)
reuse the v6 backup encoder and verifier with exactly one event and
zero named branches. Export walks the event roots and orders only
their object and receipt rows. Private restore verifies publication
correspondence for both legacy and structured rebase workspaces.
Import verifies the exact selected set before staging a native union
of missing rows. Its writer touches no branch table. Collision
checks cover both the incoming event and its model transactions.
An existing identical event requires all dependencies already present
for a no-write retry.

The focused tests cover a partly shared replica, a local transaction
collision, a valid recomputed archive with an unrelated object, exact
event and snapshot checks, and CLI import of a structured rebase event.
The focused workflow, exchange and event lifecycle suites pass 33
tests on Linux. Strict lint and Windows GNU and Android ARM64 CLI
compile checks pass. The packet includes the selected closure even when the recipient
already has some of it. Verification is proportional to the packet
and its graph checks, with ordinary native open and durability costs.
The [selected event measurement](BENCHMARKS.md#selected-reference-event-capsule-2026-11-10)
records artifact size and local export and import time.

The [thin event artifact](OFFLINE-EXCHANGE.md#omit-a-verified-shared-base)
omits the complete closure of one explicitly selected shared revision.
Export computes the difference inside the verified selected capsule.
Import pins the thin checksum before inspecting its local base, merges
ordered object and receipt rows, and checks the canonical complete
capsule checksum. Both forms share typed staging and the native writer.
The implementation uses disk-backed base object and receipt indexes.
Local work still includes reconstruction and verification of the full
selected closure. The regression covers absent and unrelated bases,
two checksum boundaries, and exact replay through the complete format
after importing the thin form. The focused suites pass 25 tests on
Linux. Strict lint and Windows GNU and Android ARM64 CLI compile
checks pass. See the [32 MiB shared-base measurement](BENCHMARKS.md#reference-event-delta-over-a-32-mib-shared-base-2026-11-10).

Event export also accepts the existing bounded recipient offer. It
selects the first offered revision in the verified event object
index, before archive encoding. The same base preserves the thin
artifact bytes and both checksum commitments. A missing or
nonrevision candidate is skipped. An offer with no eligible
revision leaves no output. The focused model and event exchange
suites pass 23 tests on Linux. Strict lint and Windows GNU and
Android ARM64 CLI compile checks pass. The [offer measurement](BENCHMARKS.md#reference-event-base-selection-from-a-recipient-offer-2026-11-10)
uses a diverged recipient with a 32 MiB shared base.

Multiple explicit bases share the selected-closure verifier and the
ordered base receipt index. Version 2 commits the complete sorted
base list, and version 1 remains the canonical encoding for one
base. The receiver verifies every base in a pinned snapshot and
reconstructs the same complete capsule. Tests cover two different
branches, order-independent export bytes, a missing second base,
a rehashed duplicate base list and exact replay across both forms.
The focused suites pass 23 tests on Linux. Strict lint and Windows
GNU and Android ARM64 CLI compile checks pass. The [two-branch measurement](BENCHMARKS.md#reference-event-delta-with-two-shared-branches-2026-11-10)
records artifact size and local verification time.

The [resumable event transfer](RESUMABLE-TRANSFER.md#resume-a-reference-event)
inventories complete and thin event artifacts by exact wire frames
and reuses the private verified chunk cache. Publication rechecks the
inventory and pins the event ID and artifact checksum before native
import. The transport cap covers the artifact, and native limits cover
the larger reconstructed closure. The CLI test resumes from a second
process and imports after the original artifact and manifest are removed.
The focused exchange suites pass 97 tests on Linux. A final event
regression verifies scratch-limit refusal and reuse of the same cache
under a larger allowance. Strict lint and Windows GNU and Android
ARM64 CLI compile checks pass. The [resumable event measurement](BENCHMARKS.md#resumable-reference-event-with-two-local-bases-2026-11-10)
uses a 16 KiB wire cap with a reconstructed capsule above 32 MiB.

A multi-branch recipient offer reads all heads in one snapshot and
walks a bounded ancestry prefix. Automatic multiple-base export
filters that offer against the verified event closure, then walks the
revision graph once to discard candidates covered by another eligible
base. The output reuses the existing single- and multiple-base
encodings. The CLI regression checks offer ordering and limits,
compares the automatic artifact to the explicit one byte for byte,
and resumes it across processes. The graph and exchange regressions
cover non-first-parent ancestry and reduction to the single-base format.
See the [multi-branch offer measurement](BENCHMARKS.md#reference-event-delta-from-a-multi-branch-offer-2026-11-10).

### SSH transfer of prepared artifacts

The [read-only SSH subsystem](RESUMABLE-TRANSFER.md#fetch-a-prepared-artifact-over-ssh)
serves a fixed archive, delta or event with its canonical manifest.
The client pins the transfer ID before opening its private cache.
Each request names up to 1,024 increasing chunk indexes. The
existing sender checks each range and the receiver keeps each
verified complete chunk across disconnections. Local import remains
a separate native verification step.

The Linux OpenSSH loopback probe exercised incorrect host and
client keys, a wrong manifest ID, truncation during the second chunk,
resumption, an exact retry and a stalled endpoint. The resumed
delta was imported and exported as byte-identical data while the
recipient retained its independent working head. The focused
exchange and CLI suites passed 25 tests, including wire framing
and truncated payloads. Strict host lint passed. Cross-compilation
checks passed for the Windows GNU and Android ARM64 CLI and the
portable WebAssembly exchange library. See the [loopback measurement](BENCHMARKS.md#resumed-ssh-delta-on-loopback-2026-11-10).

### On-demand model delta negotiation

The [SSH branch endpoint](RESUMABLE-TRANSFER.md#negotiate-a-model-delta-over-ssh)
accepts up to 256 distinct revision hints. It selects a common ancestor
from a verified snapshot of one configured branch. Historical selection
checks reachability from that branch's tip in the same snapshot. Export
uses the existing native closure verifier and canonical delta encoder.
The bounded temporary artifact outlives the source snapshot and closes
when the connection ends.

The client checks the committed delta prefix against the request before
opening its cache. It durably retains that prefix before requesting the
remaining chunks. Exact retry recovers the chosen head and base from the
cache and requires the same manifest identity. Import uses the existing
native verifier and retains a separate received reference. Source
preparation still verifies the selected closures and regenerates the
artifact on each connection.

The wire regression covers partial input, exact retry after source
advance, refusal of a private branch revision and a wrong resume
identity. It compares source files before and after the read-only
operation. The OpenSSH loopback probe also exercised incorrect host
and client keys and imported the exact older delta after source
advance. See the [negotiated SSH measurement](BENCHMARKS.md#negotiated-ssh-delta-after-source-advance-2026-11-10).
Focused core, exchange, cache and CLI suites passed 53 tests on
Linux. Strict host lint, Windows GNU and Android ARM64 CLI checks,
and portable WebAssembly exchange compilation passed.

### Complete replica bootstrap

The [complete checkpoint flow](RESUMABLE-TRANSFER.md#create-a-complete-replica-over-ssh)
serves an operator-published canonical LocalDraft backup. The inventory
hashes fixed 1 MiB blocks and validates the backup checksum. A fresh
recipient pins the project and may pin the checkpoint. Retry also
pins the exact manifest. Native restore checks the actual project,
snapshot, archive rows and reference closures before publishing the
new physical repository. An existing destination is refused. A
complete cache can be restored offline.

The focused regression exercises interrupted and completed transfers,
a forged manifest project, multiple branches, preserved DAG and
reference-event capabilities, and exact backup re-export. The Linux
OpenSSH loopback probe refuses incorrect host and client keys and a
wrong checkpoint. It resumes the original checkpoint after the source
advances and restores after the serving files are removed. See the
[clone measurement](BENCHMARKS.md#complete-ssh-replica-after-interruption-2026-11-10).
The focused backup, exchange, cache and CLI suites passed 47 tests.

### Verified SSH branch synchronization

The [branch synchronization command](RESUMABLE-TRANSFER.md#synchronize-a-remote-branch-over-ssh)
reads a bounded source ancestry prefix before selecting a transfer.
It recognizes exact local received references and their canonical
receipts. An already retained tip returns an observation without
staging a delta or creating a transport cache. Otherwise the closest
received candidate from the prefix joins the local offer. The export
is pinned to the observed head. Complete downloads enter the existing
native verifier and receive an immutable local reference.

The focused regression verifies source observation with unavailable
staging and base selection from a previously received update. A Linux
OpenSSH loopback probe exercises a no-change observation, exact
resumption after source advancement, reuse of successive received
bases and preservation of a divergent local branch. See the
[synchronization measurement](BENCHMARKS.md#ssh-branch-synchronization-with-retained-bases-2026-11-10).
The focused exchange, cache and CLI suites passed 44 tests. Strict
host lint, Windows GNU and Android ARM64 CLI checks, and portable
WebAssembly exchange compilation passed.

### Foreground SSH watch

The [watch command](RESUMABLE-TRANSFER.md#watch-a-remote-branch)
reuses one verified synchronization pass with a fresh time budget.
It emits a flushed JSON event for each attempt. SSH pipe failures
and typed repository or cache contention use capped backoff.
Once the selected delta prefix is durable, the watcher pins the
transfer ID before reading more payload. A completed download waits
for local native import without reopening SSH. Uncertain storage
stops the watcher for explicit inspection.

The Linux loopback probe covers unavailable connections, interruption
after a durable checkpoint, exact retry after source advancement,
local lock contention after a complete download, and final receipt
of the newer revision. A separate failure checks terminal reporting
for a missing local target. See the
[watch measurement](BENCHMARKS.md#ssh-watcher-retry-and-local-contention-2026-11-10).
The native regression distinguishes a live owner from quarantine
and confirms the completed storage diagnostic after the owner closes.
The focused native, exchange, cache and CLI suites passed 63 tests
on Linux. Strict host lint, Windows GNU and Android ARM64 CLI
checks, and portable WebAssembly exchange compilation passed.

### Retirement of received watch transfers

With [explicit retirement enabled](RESUMABLE-TRANSFER.md#watch-a-remote-branch),
the watcher queues a cache plan after verified native import. The plan
binds the exact transfer, project, delta receipt, physical recipient
replica and previous maintenance checkpoint. It can remove only the
selected transfer and its chunks unreferenced by any other retained
manifest. The watcher checks the retained native reference and receipt
again before continuing a recognized pending plan.

The focused cache regression preserves both shared chunks and
unrelated orphan chunks. The Linux SSH probe admits two successive
updates through a one-transfer cache and checks recovery against
the original replica and a separate physical replica with identical
history. See the [one-slot measurement](BENCHMARKS.md#ssh-watcher-with-one-cache-slot-2026-11-10).
The focused exchange, cache and CLI suites passed 60 tests on Linux.
Strict host lint, Windows GNU and Android ARM64 CLI checks, and
portable WebAssembly exchange compilation passed.

### Leased SSH synchronization sessions

The [watcher session option](RESUMABLE-TRANSFER.md#reuse-the-ssh-session)
reuses one OpenSSH child and byte stream for a bounded number of
branch observations and exact delta requests. The server advertises
a relative lease. Both CLI ends retain their existing hard process
deadlines and rotate before a configured interval would exhaust
the lease. Each round uses a fresh native source snapshot and
keeps its own completion frame.

The transport regression executes both an idle observation and a
delta round on one stream, closes the connection explicitly and
refuses an extra round. Native import still runs after a completed
round. The watcher discards a failed stream and retains any durable
resume identity for its next authenticated connection. The Linux
OpenSSH probe receives two updates on one connection, measures
idle connection reuse and checks exact resumption after a lost
session. See the [session measurement](BENCHMARKS.md#reused-ssh-watcher-session-2026-11-10).
The focused exchange, cache and CLI suites passed 43 tests.
Strict host lint, Windows GNU and Android ARM64 CLI checks, and
portable WebAssembly exchange compilation passed.

### Local compensating undo

`bimv revert preview` and `bimv revert apply` compensate one local
revision against an exact expected head. The planner verifies bounded
ancestry, compares the selected revision with its chosen parent and
checks the corresponding records at the expected head. Shared subtrees
skip by identity. The native draft writer enforces the branch head,
record preconditions and retry semantics. A conflict stops the entire
write. The original history and later independent edits are retained.
This path covers local whole-record compensation, with explicit merge
mainline selection and unvalidated results. Adapter-specific validation,
signed compensation and a persistent conflict workflow remain open.
See [undo a revision](LOCAL-FIRST-DELIVERY.md#undo-a-revision).

### Streaming native v2 export and selected states

`bimv bimopen export` streams one validated revision into a staged native
file. Its default archive preserves exact rows. `--state saved` omits
the working journal. `--state recovered` materializes the journal's
header, upserts and deletions and leaves an empty journal. The v2 journal
has no destination table for upserts, so those require a versioned host
placement declaration for the exact revision. The writer preserves all
other resources and metadata and publishes only a new path. See
[export a model state](BIMOPEN-ADAPTER.md#export-a-model-state).
Host placement generation, editor consumption, new native codecs and
large-model runtime qualification for this path remain open.

### Native 2027 record archive

The 2027 archive uses the generic declaration, immutable history and
guarded replacement writer. The ordinary path stages the complete projection.
A full-file update can explicitly bound payload scratch and spool only added
or changed payloads. That path indexes addresses and commitments and uses
pinned point reads to check exact prior bytes at unchanged addresses. Both
paths preserve raw table addresses, values and the presence of empty optional
tables. The adapter streams export into a
staged file and declares representation-only identities. This supports
archival versioning and exchange of the newer layout. Host-qualified
GUID identity, native validation and structured integration for that
layout remain separate. See [native 2027 archive](BIMOPEN-ADAPTER.md#native-2027-archive).

The read-only archive diff uses the same pinned, shared subtree
verification as structured merge opening, generalized to compare two
exact declarations without requiring a merge session. It reports row
totals, optional sampled keys, and table-inventory changes separately.
A 4,096-row core fixture checks equivalent logical budget accounting
and lower opening work than separate endpoint scans. Elapsed time for archive
diff remains unmeasured. The separate [100,000-element staging comparison](BENCHMARKS.md#native-2027-archive-staging-2026-12-02)
records import and update latency, peak RSS and exact archive checks.

### Local review proposals and discussion

The paginated `review list` command discovers proposals from reserved local
review refs and shows their immutable head, title, status and observed
source/destination-head freshness. It fails closed on malformed refs encountered
in the bounded page;
the result is read-only and carries no authorship, approval or semantic
validation claim.

The `review` CLI binds an unattributed proposal to an exact source,
destination and common base, with an optional existing candidate.
The atomic opening creates a dedicated review ref only if the
model heads match. Comments use ordinary guarded linear writes
and bind their original anchor to the opening proposal. The
typed payload uses canonical UTF-8 JSON after a domain prefix and NUL.
The `bimv/local-review-event/v1` prefix continues to encode initial
openings and comments. The `v2` prefix adds terminal and replacement
opening events without rewriting v1 history. The native
revision graph retains the complete event sequence, so later model
edits and backup/restore preserve the original discussion.
See [start a local review](LOCAL-FIRST-DELIVERY.md#start-a-local-review).
Local close and atomic supersession retain both receipts, branch
guards and reciprocal links. Signed approval, authorization and
shared intake remain separate contracts.

Signed review evidence reuses the canonical `Approve` action and
authority journal. Its validation root is SHA-256 over
`bimv/review-validation/v1` and NUL, followed by the fixed project ID,
review ID, opening revision ID and external report digest. Existing
action bytes and policy permission tags keep their interpretation.
Preparation verifies selected native closure. Retention repeats the
immutable context checks and compares review/model heads, branch
identities and the expected observed policy in one guarded writer.
The host trust wrapper retains the independently verified policy floor.
The outcome authenticates the reviewer and the declared context.
Validator execution, durable external report bytes, protected
publication and consensus ordering remain open.
See [retain a signed approval](LOCAL-FIRST-DELIVERY.md#retain-a-signed-approval).

Publication evidence reuses the existing signed `Publish` operation.
Its manifest root is SHA-256 over `bimv/review-publication/v1` and NUL,
then fixed-width project, domain and review IDs, opening revision,
expected review head, observed policy, validation profile and
validation commitment, then a big-endian 16-bit approval count and the
ascending signed approval content IDs. The approval set has one to
64 actions from distinct verified users. Current review/model heads,
record closure, bindings and known policy are checked before returning
evidence. Signed publisher inspection adds independent `Publish`
permission and exact intent verification. The caller selects the
evidence. No threshold or branch-protection decision is inferred.
See [signed publication evidence](LOCAL-FIRST-DELIVERY.md#prepare-and-inspect-signed-publication-evidence).

Signed comments reuse the existing `Comment` action and authority
journal. The text root commits `bimv/review-comment-text/v1`, NUL and
the UTF-8 text. The anchor root commits
`bimv/review-comment-anchor/v1`, NUL, fixed-width project, domain,
bound branch and review IDs, opening and parent revisions, transaction
ID and canonical anchor JSON. A v3 local review event references the
retained envelope. Native publication commits both together. Inspection
checks the exact transaction receipt and replays the author's original
policy while reporting current eligibility separately. v1 and v2 events
retain their existing formats. See
[sign a comment](LOCAL-FIRST-DELIVERY.md#sign-a-comment-and-verify-its-author).

The signed-comment packet uses the original signed append path with an
extra revision-ID equality check inside the native transaction. It
carries typed text, anchor, parent, transaction and signature, and
requires independently trusted authority evidence at the receiving
replica. The CLI stages new files and refuses replacement. The optional
attributed import uses a v4 review event after the unchanged v3 signed
comment event. Its signed `CommentImport` action requires `Import`
permission and links the source revision and signed content. Both events
and retained actions are committed atomically. Existing v1-v3 review event
bytes and the unauthenticated `import-comment` path remain readable and
available. See [offline comment transfer](LOCAL-FIRST-DELIVERY.md#transfer-a-signed-comment-offline).

## Unified generic W-01 record step

`RecordEditSession::apply_workflow_step` now owns the common structured-record
path for one W-01 step: it plans a bounded whole-record merge, prepares the
choice-bound candidate against the exact workspace checkpoint, and dispatches
to the existing atomic Integration or LinearReplay writer according to the
audited typed state. The CLI `workflow finish` path and every `workflow
replay-run` step use this API. Receipts stay typed, validation remains
explicitly absent, transaction pairs and publish separation are unchanged,
and the API adds no persisted codec or migration. Existing historical readers
and profile-specific handlers remain intact.

Verification on this source: `cargo check -p bimv-core -p bimv-cli`, strict
all-target Clippy for those two packages, and the complete `cargo test
-p bimv-core` package run passed. The core library reported **675 passed, 0
failed, 11 ignored**; all executing core integration suites passed. CLI
`workflow_list` passed **3/3**, including stop/resume of batch replay; the
structured-workflow suite passed **5 tests** when excluding its transfer case.
That remaining test reaches an existing receiver-cache ancestor check before
its workflow assertion and fails in this environment because `/home` is owned
by UID 65534; its protected-cache policy was not weakened. No new performance
claim is made. A timed multi-step replay measurement at 10 million records and
host/editor integration remain open.

## Initial local web view

`bimv web <repository> --project <id>` starts an embedded local browser view
for one selected repository. It binds an ephemeral IPv4 loopback port and
shows the project ID, bounded pages of local branches and revision history,
and local review summaries. The service retains at most one bounded all-parent
history index and reuses it as older pages load while the branch tip is
unchanged; a branch or tip change replaces that index. The initial graph walk
still observes the core's 100,000-revision default, which is not an RSS or
latency guarantee. The assets are embedded and
do not load remote resources. Each run uses a random bearer token kept in the
URL fragment; API requests also enforce the selected Host and reject a
mismatched Origin. Reads accept no body. The JSON mutation routes open,
comment on, close, or replace local review proposals. Each requires a bounded
body, an exact same-origin header, and the relevant revision and transaction
guards. Replacing a proposal atomically records the new proposal and the
predecessor's supersession. The service
accepts only loopback peers and serves no branch, model or synchronization
mutations. Its HTTP parser, authorization, history-cache invalidation and
local branch response have focused tests; the comment route tests body
truncation/limits, origin checks, exact retries and read-back of the retained
event. See the [local web view guide](LOCAL-WEB.md).

Reviews now open a bounded detail page showing the recorded branch revisions
and immutable event history, including comment text and declared anchors. The
server uses the core review-history reader and strict cursor parsing; the
browser inserts event text as text content. An open review can receive local,
unattributed comments; the browser retains the transaction ID for retry after
an uncertain reply. This does not provide verified user identities, shared
discussion, remote access, or synchronization.
The review list follows the core's exclusive cursor in pages of at most 50,
so the interface does not silently stop at its initial page.
Branch lists likewise use the core's exclusive name cursor, with at most 64
rows per response; the browser can filter the currently loaded names without
pretending to search unloaded pages.
The WebUI compares exact heads of two loaded non-empty branches through the
editor's bounded raw-record diff (4,096 changes, 100,000 node reads, 16 MiB of
encoded nodes, and 400,000 work units). A visual count summary leads the result;
record and blob IDs are available under technical details. It does not fetch
payloads, verify complete closure, or validate BIM semantics. The Model view
has a WebGL 2 renderer and bounded scene transport. The local CLI accepts
explicit scene attachments generated by a format host. Matching permanent
scene identities enable a 3D overlay with a searchable change list. Partial
coverage leaves unmatched meshes gray.
Expanded revision details expose the full revision ID and an accessible
clipboard action; if clipboard access is unavailable, the ID remains selectable.

This is a local-only starting point, not a complete web collaboration
product. It does not expose a LAN/WAN endpoint, write branches or review
proposals, provide geometry without a host scene provider or synchronize
participants. The service owns the repository while running; richer editor
integration and multi-user web flows remain later work.

## Remaining implementation sequence

Contract/conformance, the opaque adapter and the in-repository structured-adapter refactor now precede unrelated feature expansion. The following remains the full product scope after that consolidation.

Local-draft exchange supports bounded offline history union, resumable
archives and deltas, and a concrete two-replica native-model flow.
[Negotiated deltas](OFFLINE-EXCHANGE.md#incremental-local-pull) select a
retained common model revision, and the [SSH workflow](RESUMABLE-TRANSFER.md#synchronize-a-remote-branch-over-ssh)
can resume missing chunks. Shared application-level authentication,
general sparse exchange across collaboration history and network deployment
qualification remain open. The broader user-facing milestone
remains the [local BIMopen workflow](LOCAL-FIRST-DELIVERY.md).
The specification retains the advanced collaboration requirements
that follow the working local path.

1. Extend the initial version-2 native-record adapter with qualified stable lineage/identity mapping, host-supplied recovery placement, incremental editor changes and large-resource handling. Preserve existing exact archive/import/export and unsupported-version rejection.
2. Extend delivered local history, bounded native comparison/adoption and persistent record-conflict workflows with qualified semantic/dependency rules and permanent identity mapping, and extend guarded LinearSource/native-record rebase with qualified model semantics, preserve-merges and signed reapplication. Broader graph qualification remains required. Keep document-wide settings, identity collisions and coupled references explicit. Connect the delivered comparison data to a qualified editor overlay before claiming completed editor integration.
3. Extend the delivered resumable local archive and delta transfer and pinned replica inventory with further incremental catalog-history inspection, generalized sparse exchange across collaboration history and authenticated synchronization. Preserve complete replicas and separate synchronization from model integration.
4. Extend the delivered completed/proposed-history recovery with incompatible-policy administrative resolution, verified checkpoint coverage and long-history/platform qualification. Complete further power-loss, capacity, filesystem, portable persistence and materialization qualification before a stable-storage claim. Existing integrity checks and independent backups are a foundation, not closure of this gap.
5. Extend model-aware dependency validation, field-level merging, rebase provenance, staging, adapter-validated and signed revert, general-purpose workspaces and property history based on the first adapter's evidence.
6. Extend protected authentication/root lifecycle, organization identity, authenticated/signed-profile intake, quarantine/importer evidence and shared audit/admission. Retain implemented signing/host-trust interfaces and optional unsigned local drafts; further authentication work must not block the local demonstration.
7. Add resumable encrypted network synchronization, local service/IPC, live following, and qualified 3/5-voter consensus with reserve promotion and permanent-majority-loss recovery after their open contracts are resolved.
8. Complete review/comments, immutable deliveries, publication/consumption, distributed jobs, native editor integration and the heterogeneous-model/platform/long-history/security/performance qualification matrix. Execute acceptance scenarios rather than inferring product readiness from synthetic storage results.

Profiles 2/3 retain their legacy domain-local binding semantics. Explicit profile 4 adds permanent project-wide key-role/subject/device reservations, rejecting conflicting retained histories during migration. Independent host roots and remembered policy checkpoints are implemented as a separate local integration. Organization-wide identity, root rotation/disaster recovery, shared latest-policy ordering, shared audit anchors and further local model-floor/recovery qualification remain open AUT/AUD work. The delivered local model/history floor is separate from shared admission or audit ordering; domain signatures, account-state persistence and software-key storage do not establish those shared properties.

The local web view is implemented. It remains loopback-only and can open
an explicitly configured local repository catalog. Browser writes are limited
to opening, commenting on, closing and replacing local review proposals.
Shared web editing and collaboration remain future work;
cross-application interoperability remains deferred until this goal is
reached. No shared cross-application schema, producer-compatibility rule or
new adapter implementation is authorized by that discussion.

The four C ambiguities and ten D contracts remain tracked in [Open questions](OPEN-QUESTIONS.md). The experimental [local draft profile](LOCAL-STORE-PROFILE.md) specifies only a subset of local foundations and must not silently become a public shared protocol.

## Bounded scene source API

The portable `bimv_core::adapter::scene` source API defines version 1 for
read-only, derived presentation scenes without adding them to persisted model
or workflow records. A descriptor binds the project and exact revision to an
adapter declaration, scene-generator identity, coordinate system, units,
bounds, geometry coverage, and identity coverage. A checked sink accepts one
triangle mesh per object, verifies finite coordinates and in-range indices,
rejects duplicate object keys and out-of-bounds vertices, and shares bounded
object, geometry, byte, output, work, and temporary identity-index budgets.
The default caps are 100,000 objects, 10 million vertices, 30 million indices,
and 512 MiB of scene output for one generated scene; the object cap is not a
limit on the complete project's record count. These are admission limits, not
performance or capacity claims. Incomplete streams and descriptors for another
project or revision are refused. The local web interface now has bounded
chunked HTTP scene delivery and a WebGL 2 viewport with orbit, zoom, element
label search and highlighting. The local CLI can serve explicitly attached
GBSC files after verifying the complete stream and matching the project,
retained revision and adapter declaration. Wire v2 adds adapter-authored
coverage explanations and per-element presentation data. Explicit local
archival retains a checksummed scene per revision in the repository directory.
The viewer provides six section-box face controls with stencil fills on
closed meshes. A [backup with scenes](LOCAL-WEB.md#back-up-a-project-with-archived-scenes)
carries canonical history and the archived scenes with a pinned inventory.
[Selected scene packages](RESUMABLE-TRANSFER.md#send-the-scenes-selected-for-retained-revisions)
can travel separately from model deltas; the receiving replica must already
retain the revisions before attaching the verified scenes. Spatial tile
sets are supported by the version-2 scene index. Automatic regeneration by
the format host and qualification on large real projects remain open.
The browser independently checks
the exact project/revision, frame sizes, geometry bounds and
completion counters before drawing. HTTP delivery uses a fixed 64 KiB buffer;
failed provider streams do not emit a successful terminal chunk.

Six focused tests cover descriptor/version/bounds checks, exact-revision
binding, complete object count, triangle validation, duplicate identities,
cumulative limits, and temporary-budget release. Three additional wire tests
check descriptor and geometry encoding, final completeness behavior, limits,
and disconnected receivers. The complete
`cargo test -p bimv-core --locked` run passes: **685 unit tests passed, zero
failed, 11 ignored**, and every integration-test target passed. Strict
all-target core Clippy passes. The no-default-features WebAssembly core check
also passes; it reports the existing unused `with_encoded_record` helper in
`adapter/codec.rs`. A local house example rendered host-generated meshes
for two archived revisions. The viewer showed 35 objects in the original and
36 in the edited revision, where the added wall could be searched and
highlighted. The producing build skipped unsupported kinds, so both views
were marked partial. Automatic BIMopen plugin capture and large-model
rendering qualification remain open. See the
[viewer design](WEB-MODEL-VIEWER.md).

## Consolidated Linux check for the editor and viewer updates

At source commit `869309b`, a locked offline Linux workspace run passed
1,787 tests with 21 ignored and no failures. Workspace Clippy passed
with warnings denied, as did Rust formatting and JavaScript syntax
checks. A separate Chrome WebGL 2 smoke check on the retained Casa
fixture verified the modified element, its previous geometry and row
selection. On the spatial fixture, the viewer opened two visible blocks
in two requests and reopened a cached region without another download.
The browser checks used local archived scenes. They do not qualify the
production host identity handoff or network collaboration.

## Linux workspace qualification after catalog and transfer changes

At source commit `fc99917`, the locked offline workspace suite on Linux
x86-64 with Rust 1.99.0 passed **1,800 tests**, with **22 ignored** and no
failures, using `RUST_MIN_STACK=8388608` for the test process. Workspace
Clippy across all targets passed with warnings denied. Rust formatting
and syntax checks of the four JavaScript modules also passed.

With the default test-thread stack, the debug CLI test binary aborted
during command parsing. Disassembly of that build showed approximately
1.78 MiB of stack frames along the root, exchange and transfer command
augmentation path before additional calls. Boxing the command enum
payloads did not resolve the overflow and was reverted. The larger
test stack permits the suite to run and leaves the default-stack CLI
test issue open. The standalone REUSE checker was unavailable in this
environment. The changed Rust source headers were checked separately.

The CLI correction splits the transfer subcommands into flattened groups,
keeping the command names and options. In the Linux x86-64 debug binary,
the largest transfer command construction path now reserves about
319 KiB less stack before nested argument builders. With the default
test-thread stack, all 71 CLI unit tests and the 15 exchange and
resumable-exchange integration tests passed. Strict CLI Clippy and Rust
formatting also passed. The full workspace run reported above predates
this parser correction.

At source commit `d9dd3b0`, the full locked offline Linux x86-64
workspace run with Rust 1.99.0 and the default test-thread stack passed
**1,800 tests**, with **22 ignored** and no failures. Workspace Clippy
across all targets with warnings denied and the formatting check passed.
This supersedes the earlier Linux workspace run that required an
explicitly increased stack.

At source commit `444d548`, the locked offline Linux x86-64 workspace
suite passed **1,802 tests**, with **22 ignored** and no failures across
119 test groups. Strict workspace Clippy across all targets and Rust
formatting passed. All five WebUI JavaScript files passed syntax checks.
The SPDX headers of the 17 changed source and documentation files since
`d9dd3b0` were checked directly. The standalone REUSE checker was
unavailable. The local browser qualification for the changed comparison
paths is recorded in [the viewer guide](WEB-MODEL-VIEWER.md).

## Linux workspace qualification after editor recovery changes

At source commit `7fe9e8c`, the locked offline Linux x86-64 workspace
suite with Rust 1.99.0 and the default test-thread stack passed **1,823
tests**, with **22 ignored** and no failures across 119 test groups.
Strict workspace Clippy across all targets and Rust formatting passed.
All 29 Node viewer tests passed, and the four web JavaScript modules
passed syntax checks. The SPDX headers of all 69 changed source and
documentation files since `444d548` were checked directly. The standalone
REUSE checker was unavailable.

The editor tests cover opening an edit in the background, reporting verified
records, and recovering a receipt after restarting the service. Targeted
core tests also cover the deadline during proof reconstruction and a
transaction that becomes visible between the initial probe and the final
receipt check. This qualification covers Linux and the local editor protocol.
The production host plugin, runtime checks on other operating systems and
physical power-loss scenarios require separate evidence.

## Workspace qualification after detached archive materialization

At source commit `b4c9515`, the locked offline Linux x86-64 workspace
suite with Rust 1.99.0 passed **1,829 tests**, with **22 ignored** and
no failures across 119 test groups. Strict workspace Clippy with all
targets, Rust formatting, all 29 Node viewer tests, and web JavaScript
syntax checks passed. Changed source and documentation SPDX headers
were checked directly. The standalone REUSE checker was unavailable.

The same source passed locked offline workspace compilation checks for
Android ARM64, Windows x64 GNU and MSVC, and macOS ARM64. On
`wasm32-unknown-unknown`, the core, BIMopen adapter, exchange, and Rust
editor client passed with default features disabled. These were
compilation checks. Runtime evidence for this checkpoint is Linux-only.

## Workspace qualification after private editor batch streaming

At source commit `edcff64`, Rust 1.99.0 on Linux x86-64 passed the
locked offline workspace suite with **1,831 tests**, **22 ignored** and
no failures across 119 test groups. Strict workspace Clippy with all
targets, Rust formatting, all 29 Node viewer tests, and all four web
JavaScript syntax checks passed. Both SPDX header fields were checked
directly in the 25 changed source and documentation files since
`b4c9515`. The standalone REUSE utility was unavailable.

The same source passed locked offline workspace and test compilation
checks on Android ARM64 and x86-64, Windows x64 GNU and MSVC, and macOS
ARM64. The Android and macOS builds warned about an unused helper in
the credential tests. Both Windows builds warned about a mutable test
fixture builder used only on Unix. The portable core, BIMopen adapter,
exchange, and Rust editor client compiled on
`wasm32-unknown-unknown` with default features disabled. These
cross-target results check compilation. This checkpoint has runtime
evidence on Linux.

The two target-specific test warnings were then removed. The credential
and editor test targets compiled without warnings on the same five
native cross-targets, and all 35 selected Linux tests passed. The linked
Windows x64 GNU executable also passed the large batch file test under
Wine 11.0 using a preinitialized isolated 64-bit prefix. The test
staged a payload above the control frame limit, cut the commit response,
and recovered the exact receipt and record on reconnection. This is
compatibility-layer runtime evidence for that workflow. Native Windows
execution, OS credential providers, and power-loss durability still
require separate qualification.

## Workspace qualification after scoped scenes and live head observation

A clean, locked, offline Linux workspace run at `e2ab797` completed
119 Rust test groups with 1,834 passed, zero failed and 22 ignored.
Workspace formatting and Clippy on all targets for the Linux host
passed with warnings denied. All WebUI JavaScript files passed syntax
checking and the viewer suite passed 29 tests. The standalone
WebAssembly scene plugin has separate checks described in
[the viewer documentation](WEB-MODEL-VIEWER.md).

The REUSE command was unavailable. A direct SPDX check since the
previous consolidated qualification found 30 changed files with the
expected headers and one generated lockfile covered by `REUSE.toml`.
The run used a disposable build directory and removed it after
completion. This is Linux workspace evidence. It does not extend the
runtime qualification of the other supported operating systems.

At `b20a409` the locked, offline workspace checks, including tests and
other Cargo targets, completed with warnings denied for Android ARM64
and x86-64, Windows x64 GNU and MSVC, and macOS ARM64. The portable core,
BIMopen adapter, exchange and Rust editor client compiled for
`wasm32-unknown-unknown` with default features disabled. The standalone
scene export plugin also built in release mode for `wasm32-wasip2`
against BIMopen's command interface. These cross-target checks do not
establish native runtime or installer behavior.

The Windows x64 GNU test executable built from `23350fc` ran two editor
flows in an isolated Wine 11.0 prefix. One exercised `try_head`, a
large edit batch and exact receipt recovery after the commit response
pipe was closed. The other received an offline branch, rebased local
work onto it and published only the working branch. Both tests passed.
The Wine prefix and build directory were removed. These results cover
execution through Wine on Linux, with native Windows runtime and
installer qualification still open.

## Workspace qualification after received-branch paging and recovery preflight

At `142eb64`, the locked, offline Linux workspace suite passed 1,839
Rust tests across 119 groups, with zero failures and 23 ignored entries.
Of those entries, 19 are subprocess workers selected by their parent
tests. The other four cover two catalog scale variants, an OpenSSH
loopback fixture and a disposable operating-system credential store.
Workspace formatting and all-target Clippy passed with warnings
denied. The updated web application passed Node syntax checking and
all 29 viewer tests passed.

The run covered refusal of oversized recovery input before history
reconstruction, exact discovery of a received head after editor
intake, and resuming a received branch page at the original cursor
after storage contention. A separate simulated browser fetch test
exercised the retry delay, cursor preservation, newer-request
replacement and permanent error handling for branch pages.

Both SPDX tags were verified directly in the 12 files changed since
`8567f9d`. The standalone REUSE utility was unavailable. The temporary
build directory was removed. This checkpoint qualifies the Linux
workspace test run and does not add native evidence for other hosts.

## Linux workspace qualification after editor conflict inspection

At `e4d3c96`, a locked, offline Linux workspace run passed 1,842 Rust
tests across 119 groups, with zero failures and 23 ignored entries.
All workspace targets passed Clippy with warnings denied. Rust
formatting and all WebUI JavaScript syntax checks passed, and the Node
viewer suite passed 29 tests. The run covered the retained revision
verifier, exact structured conflict inspection and export, editor
conflict transport, resumable transfer diagnostics and local web
attachment and branch pages.

Both SPDX tags were verified directly in the 40 files changed since
`8567f9d`. The standalone REUSE utility was unavailable. The build used
a disposable directory that was removed after the run. This was a
Linux runtime qualification; the other targets have separate
[compilation results](PORTABILITY.md#cross-target-compilation-of-editor-conflict-inspection).

## Linux workspace qualification after offline comment inspection

At `ab6e850`, the locked, offline Linux workspace passed 1,842 Rust
tests across 119 groups, with zero failures and 23 ignored entries.
Workspace formatting and all-target Clippy passed with warnings
denied. All WebUI JavaScript syntax checks and the 29 Node viewer
tests passed. The run covered signed comment packet inspection and
attribution, divergent replica refusal, and saved TSV previews.

Both SPDX tags were verified directly in the 16 files changed since
`730bf0b`. The standalone REUSE utility was unavailable. The disposable
build directory was removed. This run establishes Linux workspace
evidence for the stated revision.
