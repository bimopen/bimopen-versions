<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Open questions and implementation contracts

Status: open. The English consolidation does not invent resolutions. A coherent architecture can support a prototype while the public protocol and product qualification remain unfinished. No percentage-complete claim is made.

## Important ambiguities

The user resolved [adapter contract](ADAPTER-CONTRACT.md) decisions A-01 through A-04: structured exact-record preservation, opaque exact-file preservation, one adapter/model per model revision with a root-committed declaration, whole-artifact opaque conflicts and explicit historical coexistence/migration. BIMopen will supply permanent element GUIDs, a generated versioned/fingerprinted reference schema and in-memory batches; the engine must not invent them. These decisions do not close C-01 through C-04 or D-01 through D-10. Unrelated feature growth remains stopped during contract/conformance/adapter consolidation; external adapter transfers and new shared repositories still require the user's later go-ahead.

### C-01. Live following versus synchronization without implicit merge

SYN-01 separates synchronization from integration, while COL-01 and COL-02 require confirmed shared operations to reach collaborators. Proposed clarification: fetching content and following a branch are separate actions. An editor following a compatible confirmed linear sequence may apply that sequence according to explicit preconditions. Receiving bytes must not silently merge divergent histories.

Preserve pending local work, check its dependencies, and expose any reapplication or conflict. Define a state machine for preview, locally durable, pending, admitted/confirmed, conflict, and autonomous work. This must explain when the editor advances a working view and when integration requires a decision. The state sketch in the specification is not that completed contract.

Proposed editor transitions for a followed branch:

| Event | Visible result | Working model and refs |
|---|---|---|
| An update is only announced or its transfer is interrupted | Transfer pending, with the last complete revision still available. | Leave the working model and refs at their previous revisions. |
| An exact update and its complete closure are retained | Show the received revision and whether it is equal, ahead, behind or diverged. Indicate the source verification state independently. | Store the received observation separately from the editor base. |
| An explicitly followed head advances linearly from the displayed base | Preview the exact target. Automatic application requires a clean document, compatible adapter declaration, and the agreed host application protocol. | Compare the expected base again immediately before application. Advance the displayed base only after the host acknowledges the new document state. |
| The host has unsaved edits, a pending save, or an incompatible adapter | Keep the incoming preview available and show the reason application stopped. | Preserve the editing session and exact received revision. Require an explicit action to integrate or replay. |
| The received revision diverges | Show both endpoints and offer the existing integration or replay workflow. | Keep working and received refs distinct until a guarded local operation completes. |
| The followed device or quorum is unavailable | Show the last verified observation as stale and allow durable local drafts. | Continue on the local draft branch. Reconnection starts by comparing exact revision IDs. |

A shared confirmation and a successful editor application are distinct
events. The first is evidence about an authoritative ref. The second
reports the host document state. A receiver must be able to recover after
either event without implying that unsaved work was published. A delayed
application acknowledgement must include exact base and target IDs, so a
reply from an earlier follow operation cannot acknowledge a newer one.

The existing editor preview checks its pinned working head on both sides
of the graph query and reports matching adapter declarations and a prepared
edit. This is a read-only input to the proposed transitions. The host still
needs to report unsaved document edits and its application outcome. Before
enabling automatic following, decide which confirmed sources are eligible,
whether a clean editor can opt in per branch, and how the host persists and
reconciles an interrupted application across restarts.

### C-02. Signed intent, admission result, and reapplication

A signature cannot remain valid after changing signed base, data, or references. Proposed clarification: keep the original envelope immutable, separate admission and revision-container receipts, and create a new signed action when reapplication changes signed content or requires resolution. Automatic operations require explicit delegation and source provenance.

Define observed base separately from read/write preconditions. Requiring the entire model head to remain unchanged for every edit would unnecessarily serialize independent work. The final shared reference update must still be ordered and conditional. Specify exactly what can be admitted without a changed user signature and what requires a newly signed action. Relevant requirements include VER-01 through VER-03, AUT-08, AUT-09, AUT-16 through AUT-18, and PER-07.

### C-03. Bootstrap with one or two devices

The stable shared profile specifies 3 or 5 voters; a single workstation may work locally and the prototype may start with two clients. Proposed clarification: define a local profile without distributed availability guarantees and a shared profile with the specified quorum. Define the transition without losing repository identity, history, or authorization evidence.

Do not imply that three people are needed to start modeling. If a smaller shared voter configuration is desired, adopting it is an additional explicit decision with reduced guarantees, not an implicit change to CON-01.

Proposed migration for a project that started with one or two devices:

| Stage | Required evidence | User-visible behavior |
|---|---|---|
| Local draft | A retained project ID and ordinary local heads. | Keep working and exchanging drafts while no shared authority exists. |
| Prepared genesis | An explicit initial revision, authority domain, initial membership of 3 or 5 eligible voters, and the authority's initial policy. Each names the same project and exact initial revision. | Show the selected revision and participants. Preserve every local branch, including a second device's divergent head. |
| Catch-up before confirmation | Each participating voter verifies the selected revision's complete retained closure and reports what it has made durable. | Keep the local branch editable. Show a pending bootstrap while the required confirmations or durable copies are missing. |
| Confirmed genesis | The selected consensus protocol commits one bootstrap entry, with the required durability evidence for the initial revision. | Expose a distinct confirmed shared head. Advance the shared observation only from that committed entry. |
| Resume or join | Discover the existing authority domain and verify membership and the committed checkpoint. | Join as authorized without treating a disconnected copy as a new authority. Reconcile local drafts through explicit integration or replay. |

The initial shared head points to an existing retained revision. The
transition preserves revision IDs, ancestry and attribution. Unsigned
draft history stays unsigned. A source may continue drafting from its
own head during bootstrap. A head selected for bootstrap is immutable,
so a later local save does not silently change the proposed starting point.

Before choosing a durable encoding, decide who authorizes genesis and how
independently prepared genesis proposals for the same project are resolved.
The consensus protocol only orders proposals within a configured authority
domain. Separate disconnected genesis attempts need an explicit identity
and trust rule. A client seeing incompatible authority evidence must stop
shared confirmation and continue allowing local work. A lost response
after successful confirmation must recover the same genesis by its exact
request identity. Test both conflicting genesis proposals and a retry
after losing the first response before claiming the transition is safe.

### C-04. Permanent loss of the original majority

Temporary loss is handled by autonomous work and later integration. The case where the old majority never returns needs an administrative recovery protocol.

Proposed clarification: use prearranged recovery authority, document the recoverable state selected, and create a new authority domain/epoch. This is not an ordinary election by the old quorum, and it does not prove that the selected snapshot includes every update ever confirmed elsewhere. Preserve original history and evidence. Returning old nodes cannot automatically govern the new domain. An isolated old partition cannot learn a revocation or recovery decision it has never received; the procedure cannot promise to stop it remotely.

#### Proposed recovery sequence

1. **Collect surviving evidence.** Record the last confirmed checkpoints
   each surviving participant can prove and the exact local draft heads
   available for reconciliation. Keep conflicting checkpoint claims and
   source attribution. A later timestamp or a larger local sequence number
   cannot decide between authority histories.
2. **Select the recoverable checkpoint.** Verify its native revision and
   ancestry on the proposed source replicas, then verify every additional
   artifact required by its profile. Record any known later confirmed
   checkpoint that is unavailable, including whether the loss affects
   model data or policy. Preserve the old policy and its evidence alongside
   the chosen model checkpoint.
3. **Authorize a new domain.** Apply the recovery authority arranged before
   the failure. The proposed authorization binds the same project, old
   domain, selected checkpoint, available policy evidence, new domain,
   initial membership, and a declaration of known missing evidence. The
   original checkpoint and drafts retain their original identities and
   attribution. The new authority establishes its own confirmed starting
   point through the normal bootstrap durability checks.
4. **Resume and reconcile.** A client learns the transition only after
   checking the recovery authorization against its own trusted policy.
   Once learned, it can read and export old history but can publish new
   shared work only through the accepted domain. A returning participant
   contributes exact old history or a draft for explicit integration.
   Newer old-domain evidence is surfaced for review and cannot silently
   replace the selected checkpoint.

If recovery authorization is missing or competing authorizations
cannot be ordered by the trusted policy, continue with autonomous
branches and local delivery. Separate independently recovered domains
are distinct histories, even if they started at the same model content.
Do not use the project ID, hostname, remembered vote, or equality of
revision IDs as a substitute for the authority decision.

The local `verify --revision` command can check the selected native
closure. It cannot certify authority, continuity of policy, knowledge
of higher confirmations or long-term availability of that closure.

Decisions still needed are the recovery authority and threshold,
which policy evidence it must possess before acting, and whether an
explicit administrative decision may accept a known lost confirmed
update. Qualification should include two incompatible recovery
attempts, a lost bootstrap response, restart before the new domain is
durable, and a returning voter carrying a later confirmed checkpoint.

## Generic workflow persistence decision W-01

The user accepted **A on 2026-10-29**: one tagged core-owned workflow schema shared by Integration and LinearReplay, with distinct typed state machines and common record/storage algorithms. The [adapter contract](ADAPTER-CONTRACT.md#w-01-proposed-common-workflow-persistence) retains B as the reviewed, unselected alternative. The [portable codec and typed lifecycle](ADAPTER-CONTRACT.md#implemented-workflow-data) is implemented. Guarded native genesis, checked choice updates, retained lookup and complete choice-bound candidate preparation are implemented. The [atomic Integration completion](ADAPTER-CONTRACT.md#atomic-native-integration-completion) publishes the model and terminal workspace together. The [native LinearReplay path](ADAPTER-CONTRACT.md#native-linearreplay-applyskip) completes ordered steps through Ready. The [guarded replay publication](ADAPTER-CONTRACT.md#guarded-native-replay-publication) verifies the retained event in backup, restore and offline intake. The [guarded cancellation](ADAPTER-CONTRACT.md#guarded-native-workflow-cancellation) closes the workspace independently of model ref movement. The [explicit structured CLI](STRUCTURED-WORKFLOW-CLI.md) uses this local lifecycle. Broader end-to-end qualification and legacy normalization remain unfinished. Original legacy readers/handlers and separately gated writer-default changes remain required. W-01 does not reopen A-01 through A-04, authorize host adapter transfers, or authorize cross-application interoperability.

Separately, the user authorized a local read-only WebUI slice. It is not a
network collaboration protocol or authorization to add remote editing.

The [common status command](STRUCTURED-WORKFLOW-CLI.md#inspect-an-older-workspace)
routes retained native integration and replay checkpoints to their original
readers. Continuing or migrating an active legacy workspace still requires
its original writer or an explicitly qualified transition.

## BIMopen host handoff for versioned records

A Linux probe loaded the same distribution villa sample twice with the
BIMopen host loader. Each in-memory document added a different element
value. Both additions received the same local number and the same UID.
Both scoped change sets reported one addition. The saved source checksum
matched before and after the probe. The host allocation uses the project
UID and the next local element number, so this evidence rules out treating
that UID as a partition-safe birth identity in projection 2.

The host handoff is ready for qualification when it can supply all of
the following evidence:

- Allocate distinct permanent birth GUIDs in the two-copy scenario.
  Preserve existing GUIDs across edits, save/reopen and local-ID
  remapping. A deletion followed by a new birth needs a new GUID.
- Export the reference schema generated by BIMopen with its version and
  fingerprint. Include at least one test where a schema change is
  detected by the adapter. Record supported and unsupported kinds
  and the dependency coverage it may claim for validation.
- Pin a snapshot for the declared model revision and produce incremental
  batches from the same document. The scoped element change collector
  supplies an element ID and its prior element or absence. The host
  integration must also account for non-element records in the chosen
  projection and produce the exact before/after record changes. Compare a
  series of emitted batches with independent full projections.
- Materialize a merged result in the host, including reassignment of
  colliding local numbers and rewriting references. Reproject it and
  verify the committed record addresses and bytes. Include a replica
  restart and a retry of the same original batch in this check.

The command plugin can capture the current document for presentation.
The editor protocol already consumes exact projected batches. The
coordinator still needs to choose how the host provides a pinned change
stream, how legacy records receive their GUID correspondence, and what
generated schema artifact the adapter reads. Repository transfer remains
pending coordination and approval.

## BIMopen host handoff for versioned scenes

The public command-plugin interface can read geometry from the current
document and queue host file effects. It exposes neither a successful-save
callback nor the private supervised editor connection. Review with the
BIMopen coordinator whether the host will dispatch a scene task after a
successful Version save, and how the task will pin the exact document
state until the native revision receipt and geometry agree. The task
also needs the requested view identity and explicit coverage, including
runtime plugin geometry. Keep the supervised pipes and the inbox under
native host ownership. The native producer staging helper and the
editor-side attachment call are implemented. Automatic invocation from
BIMopen and bounded regional queries from the host remain open.

## Implemented local policy subset

Independent host root confirmation and remembered policy checkpoints now have an experimental implementation in [host trust](HOST-TRUST.md). Exact public pending inputs and a protected redo witness cover the implemented two-store policy write/recovery subset of D-02/D-05. Invalid requested changes cannot erase valid observed policy, and pending recovery preserves newly observed competing policies while retaining its barrier. This does not close D-02/D-05, root rotation or C-04.

A local native-draft probe demonstrated that primary commit-slot checksum damage can make backend recovery select an earlier valid revision after a later acknowledged commit. This is separate from the host-store header/witness checks. D-02/AUD-03 must define an independently retained model/history anchor, uncertain-write publication, quarantine and verified recovery; application graph integrity alone does not establish the last acknowledged state. Do not parse a dependency's private file header as an unversioned production protocol or call silent fallback a completed recovery contract.

A universal native mutation recorder now captures every authoritative writer through an opaque transaction boundary, including deferred policy operations, paired changes and bulk intake/restore. New replicas now add an independent prepared/completed storage floor, retained exact redo, guarded opening and explicit completed-history reconstruction into a new physical replica. Pending intentions still quarantine on normal opening. An explicit, exactly confirmed recovery can reconstruct and publish the proposed state into a new replica after independent policy checks; it never automatically replays into the original. The [model/history durability plan](MODEL-HISTORY-DURABILITY.md) preserves the distinction between already acknowledged effects and unresolved prepared intentions, which must not bypass learned revocations. D-02/AUD-03 remain open: this implements selected-proposal recovery with exact retained host operations, not general administrative fork reconciliation, shared audit or filesystem/platform qualification.

The current account store serializes short local operations globally. It relies on protected account-local storage and filesystem durability, excludes whole-store-and-witness rollback by an administrator or the same account, and cannot discover unseen revocations. Shared ordering, administrative reconciliation outside the implemented exact pending-operation subset, shared audit floors, a qualified account-state migration/recovery procedure, platform deployment and multiuser performance remain unfinished. A permanently incompatible pending policy fork requires a future explicit recovery procedure; the current CLI fails closed instead of discarding either history.

## Unfinished contracts

| ID | Contract | Evidence required before closure |
|---|---|---|
| D-01 | Events, revisions, blobs, refs, identities | Versioned schemas, canonical encoding, hashes, signatures, compatibility and cross-platform vectors. |
| D-02 | Cross-file persistence and recovery | Write ordering, acknowledgement levels, resource durability, root/materialization recovery, crash evidence. |
| D-03 | Synchronization and completeness | Wire messages, bounded transfer, dependency closure, idempotency, restart/resume, verified completion criteria. |
| D-04 | Consensus and control plane | Selected library, membership transitions, policy ordering, admission receipts, and linkage to durable blob quorums. |
| D-05 | Library, CLI, service | The [supervised local owner](EDITOR-STDIO.md) covers one pipe connection, bounded requests, exact local receipt recovery, explicit detached intake with cache and received-reference discovery, guarded local integration and a cancellable comparison worker. Multi-client authentication/delegation, automatic watcher intake and broader background native work remain open. |
| D-06 | Initial adapter profiles | Supported entities and versions, identity mapping, unknown-data preservation, merge limits, round-trip qualification. |
| D-07 | Semantic merge and coordination | Ordered aggregates, types, hosts, units, coordinate systems, discipline references, validation rules. |
| D-08 | Daily workflows | Drafts, staging, revert, workspaces, interrupted operations, review state, property history, recovery. |
| D-09 | LAN/WAN operations | Enrollment, discovery, peer contacts, supported relay deployment, reconnect, diagnostics. |
| D-10 | Capacity and performance | Corpus, hardware, users, history/resource growth, measured end-to-end budgets and failure workloads. |
| D-11 | Multi-artifact projects and viewers | Portable project paths, composed adapter roots, shared revision/merge semantics, safe per-format viewers and bounded previews. See [project artifacts](PROJECT-ARTIFACTS.md). |

### D-04. Consensus library evaluation

Two Rust libraries provide a starting point for the crash-fault consensus
required by CON-01 through CON-09. This is a shortlist. Shared repository
confirmation and the dependency choice remain open.

| Candidate | Interfaces relevant to this project | Integration work |
|---|---|---|
| OpenRaft 0.9 | Learners, dynamic membership, an application state machine and snapshot replication. Upstream lists MIT and Apache-2.0 licenses. | Implement durable log and state-machine storage, authenticated RPC, portable snapshots and a model-content durability gate. The application must enforce catch-up of model content before a learner becomes a voter. [Upstream](https://github.com/databendlabs/openraft) [Membership API](https://docs.rs/openraft/0.9.26/openraft/docs/cluster_control/dynamic_membership/index.html) |
| raft-rs | Low-level `RawNode`/`Ready` integration and `ConfChangeV2` for joint membership. Upstream uses Apache-2.0. | The host drives protocol ticks, persists and advances ready work, provides the state machine, and owns the network and snapshot plumbing. [Upstream](https://github.com/tikv/raft-rs) [Membership API](https://tikv.github.io/doc/raft/prelude/struct.ConfChangeV2.html) |

Evaluate OpenRaft first. Its explicit learner and membership interfaces
reduce the amount of consensus lifecycle plumbing required from the
host. Keep raft-rs as a fallback if the storage, maintenance, portability
or dependency audit fails. Select and pin an exact release only after
reviewing its supported targets and resolved dependency notices. Keep
the dependency outside the core and local editor path.

#### Acceptance for the first proof of concept

1. Replicate an exact project checkpoint identified by project, authority
   domain, expected shared head and proposed revision. Network delivery
   alone does not publish an application checkpoint. Validate every
   state-machine transition against that exact context and deduplicate
   replayed requests.
2. With three voters, lose the leader and keep confirming with the other
   two. With five voters, confirm with three. Partition a voter together
   with two non-voters and prove that all three can keep local drafts
   while the single original voter cannot confirm or promote a reserve.
3. Before proposing the change, establish that a quorum of the effective
   voter configuration durably retained the required model closure.
   Each retention acknowledgement is bound to the exact candidate and
   membership context. Keep it pinned until outcome and retention rules
   allow release. During a joint configuration, check the required old
   and new majorities. Restart between content flush, log commit, state
   application and receipt publication and verify that no acknowledged
   head is missing required content.
4. Promote a caught-up learner through the library's membership API,
   crash during the transition and ensure the old node cannot regain a
   vote by restarting. Exercise snapshot installation with an incomplete
   model closure and require an explicit pending or refusal result before
   the node becomes eligible to confirm a new revision.
5. Measure local save, content staging, quorum confirmation and application
   separately. Compare the same revision and closure after each fault.
   Run the local editor with no shared service and preserve its ability
   to save, export and later reconcile.

Questions before implementing the persistent shared profile include
the authenticated RPC and enrollment mechanism, the independent
durability evidence used for model closure, and the authority rules for
genesis and permanent quorum loss. An experiment may exercise the
library without deciding those contracts. LocalDraft revisions, ordinary
SSH intake and local signed evidence do not imply shared confirmation.

A potential relay is not a deployed relay. The experimental [local integration workflow](LOCAL-INTEGRATION.md) implements persistent raw-record conflicts and atomic local publication, with explicit semantic-validation absence. The separate [local DAG extension](MERGE-DAG.md) adds real multiple-parent model history and bounded all-parent graph queries. The separate [edited-resolution extension](EDITED-RESOLUTIONS.md) adds owned whole-record values, adapter-2 replay and incomplete recognized-reference consequences. These local subsets do not close D-07/D-08, permanent identity, qualified rebase semantics, shared review or the complete integration/admission contracts.

The experimental [offline exchange](OFFLINE-EXCHANGE.md) implements full local-draft object/transaction union, stable forwarded observations and explicit received references without advancing local model branches. The later [local archive transfer](RESUMABLE-TRANSFER.md) adds whole-chunk resume and explicit [cache lifecycle operations](TRANSFER-CACHE-LIFECYCLE.md). The [pinned inventory](REPLICA-INVENTORY.md) and [paired inventory differences](PAIRED-REPLICA-INVENTORY.md) provide read-only native observations after complete verification. These subsets do not close D-03/D-09: source identity, signed-profile synchronization, sparse negotiated exchange, authenticated remote transport and LAN/WAN deployment remain open. Its append-only catalog audit now reads one current snapshot and audits changed rows through bounded adjacent-revision comparisons, with compact indexes charged to the existing shared scratch limit. The synthetic 80-publication regression stays within 300 record/revision work units; a separate single release run publishes and verifies the configured 10,000-advertisement ceiling, rejects the 10,001st, reopens cold for a full history audit and verifies every paged advertisement. This qualifies the local catalog ceiling and cold reopen for that fixture only; production latency, full-history transfer capacity, concurrency and real BIM workloads remain open. Protected replicas now detect an older database against their retained independent completed floor, including catalog-only intake. Rollback of the database together with all independent evidence remains undetectable without another anchor; general pending/fork administration and platform qualification remain open.

The [local review draft](LOCAL-FIRST-DELIVERY.md#start-a-local-review)
retains exact proposal context and immutable comment anchors. It
implements a local subset of D-08. Shared review lifecycle and transport,
host anchor interpretation, cross-replica discussion and exact
approved publication remain open. Local signed comments retain their
envelopes and original authorship through revocation and restore.
[Offline comment transfer](LOCAL-FIRST-DELIVERY.md#transfer-a-signed-comment-offline)
can replay an exact comment on a compatible signed replica. Divergent
discussion intake, broader import audit and general signed-profile
synchronization remain open; the optional signed importer attribution for
exact comment packets is implemented. Signed local review evidence can be
retained at the presented policy after native closure verification.
External validation, profile transition ergonomics and protected
publication remain separate.

### D-08. Reconcile divergent signed review comments

A reviewer can sign a comment offline against a retained review opening,
model anchor, parent discussion event, transaction and policy. If two
reviewers do this independently from the same parent, the current exact
packet importer can activate one path only. The existing discussion
reader walks first parents. Giving the discussion a second parent alone
would leave comments on that path undiscoverable through the current
reader.

| Option | Consequence |
|---|---|
| A separate retained import into the destination discussion | Keep the original signed action and source revision as immutable evidence. An explicit import event on the destination discussion links to that evidence and records the recipient and current policy separately. Existing discussion order remains stable. Closure verification, backup and exchange must retain the original evidence with the import. |
| A discussion DAG with explicit integration | Keep both independently authored paths as discussion ancestry. Every reader, cursor, approval context and export must handle multiple parents and give a stable order to concurrent comments. Exact legacy histories remain readable as linear discussions. |

The accepted policy is a separate, explicit attachment to an open
destination discussion. The local recipient must have current
`Import` permission, and the original comment must be eligible under
current policy. Verify the exact original envelope, review, anchor,
signing policy and source revision before showing the attachment for
confirmation. Bind the new action to the exact destination discussion
head. Retain the original author and the recipient who attaches the
comment as separate verified identities.

A comment from a superseded policy is eligible for attachment only
when current policy permits it. Comments incompatible with current
policy and packets for closed proposals remain available for evidence
inspection outside the active discussion. Attachment does not reopen
the proposal, move a model branch or transfer an approval to a
different candidate. The existing version-1 exact importer remains
available for linear transfers.

The Rust preflight verifies the packet, current source eligibility
and exact open destination head, and constructs a distinct
`comment_attachment` intent. The intent carries the same provenance
fields as the linear importer with its own operation tag and requires
explicit confirmation and the recipient's `Import` permission. A
linear import signature cannot authorize an attachment.

The Rust writer stores a version-5 discussion event containing the exact
signed packet in the same native transaction as the retained source
and recipient actions and the transaction receipt. It rechecks current
policy and the expected head before publication. Exact retries return
the retained revision. Fresh attachment rejects repeated source actions
by walking the exact destination ancestry, with a 4,096-event cap.
Exceeding the cap refuses that attachment rather than assuming it is
unique. A scalable index for long discussions remains open. The
current backup path retains the complete event and signed action
table. The CLI exposes preparation and signed attachment. General signed-profile
exchange, managed evidence-only retention and signing or attachment from
the WebUI remain open. The browser displays the retained attachment, its
anchor and original author alongside the separate recipient action.

Qualification should create two replicas with one signed comment each
at the same original parent. Exchange the source evidence, preserve
both authors and anchors, retry a lost import response, and verify
backup and restore. Exercise a stale destination, a changed source
envelope, repeated source delivery, a closed proposal and a revoked
source author. For a transfer outside the accepted policy, test that
the packet can be retained as evidence without becoming an active
discussion entry.

The [signed publication evaluator](LOCAL-FIRST-DELIVERY.md#prepare-and-inspect-signed-publication-evidence)
checks a caller-selected approval set and publisher signature without
moving refs. Registered branch identities still permit ordinary
unsigned draft commits. The controlled phase needs an explicit
protection policy and a native gate covering every ref writer.
The authority for enabling or disabling protection, and the durable
publication receipt and transition contract, remain open.

The [incremental local pull](OFFLINE-EXCHANGE.md#incremental-local-pull)
adds selected native closure transfer between accessible repositories.
It verifies the selected destination closure before publishing a received
ref. [Portable incremental bundles](OFFLINE-EXCHANGE.md#portable-incremental-bundles)
transfer the exact native closure difference against an explicit
base through a file. [Local delta resume](RESUMABLE-TRANSFER.md#resume-a-portable-delta)
retains exact chunks across processes. A portable revision offer lets
the sender choose a shared candidate without a network session.
Event-enabled sources can select model-only exchange explicitly.
A [reference-event capsule](OFFLINE-EXCHANGE.md#transfer-a-retained-reference-event)
moves one retained event with its exact immutable dependencies and no
branch observations. Explicit bases or a recipient's multi-branch
revision offer can omit the union of shared revision closures.
[Event transport resume](RESUMABLE-TRANSFER.md#resume-a-reference-event)
retains verified frames across processes for both artifact forms.
[SSH fetching](RESUMABLE-TRANSFER.md#fetch-a-prepared-artifact-over-ssh)
resumes a prepared artifact. [On-demand SSH negotiation](RESUMABLE-TRANSFER.md#negotiate-a-model-delta-over-ssh)
selects a common base for one configured branch. A [published SSH checkpoint](RESUMABLE-TRANSFER.md#create-a-complete-replica-over-ssh)
can bootstrap a complete LocalDraft replica. [Branch synchronization](RESUMABLE-TRANSFER.md#synchronize-a-remote-branch-over-ssh)
checks an exposed branch and retains verified updates in separate
received references. A [foreground watcher](RESUMABLE-TRANSFER.md#watch-a-remote-branch)
repeats this pass with bounded retry and resumable transport. A
persistent owner for editor following, checkpoint publication,
resumable native transactions, BIMopen Versions peer enrollment and shared
completeness remain open.

The [selected native-save recovery owner](SELECTED-NATIVE-SAVE-RECOVERY.md) reconstructs one exact retained save and permits explicit guarded continuation. It does not discover a pending queue, grant cancellation authority, consume an editor generation or complete D-02/D-08. Materialization, editor restart/consumption and broader recovery administration remain separate contracts.

A limited qualified adapter is an acceptable first scope; opaque file preservation is not object-level collaboration. A successful data merge, a shared revision, a consumed discipline model, and an approved delivery remain distinct states.

An initial version-2 raw-record preservation/comparison subset of D-06 is implemented in the [BIMopen adapter](BIMOPEN-ADAPTER.md). The separate [recognized-reference inspector](NATIVE-REFERENCES.md) adds read-only typed-path findings with explicitly incomplete coverage. These subsets do not close permanent identity mapping, qualified dependency/semantic integration, migration pairs or editor qualification. [Selected-state export](BIMOPEN-ADAPTER.md#export-a-model-state) can materialize native v2 recovery given a complete placement declaration. Host generation of the declaration and qualification against later native codecs remain open. The [2027 archive](BIMOPEN-ADAPTER.md#native-2027-archive) preserves table records with representation-only identity. A per-project identifier derived from a local sequence is reproducible across disconnected births. Projection 2 requires a host-owned identity scheme that distinguishes those births and an explicit historical correspondence.

A read-only inspection of BIMopen commit `3953a11ba` found that its stored
element `Uid` is currently derived from the project UID and the document-local
`ElementId` when an element is added (`crates/model/src/uid.rs` and
`crates/model/src/document.rs`). Two disconnected copies of the same project
can therefore assign the same `ElementId` to separate births and derive the
same `Uid`. BIMopen Versions must not treat this current value as collision-free birth
identity for projection 2. The host must provide a GUID scheme that distinguishes
those births, plus an explicit correspondence for existing elements, before
the adapter can claim permanent identity across branches.

The BIMopen native format remains evolving. D-06 must qualify versioned codecs, identity-scheme mappings, logical projection/canonicalization and explicit migration pairs; current native table layouts are observations rather than a frozen integration contract. See the [local-first delivery plan](LOCAL-FIRST-DELIVERY.md).

Rust, English maintained content, and AGPL-3.0-or-later are selected project decisions. They do not close these technical contracts. See [architecture](ARCHITECTURE.md) and [acceptance scenarios](ACCEPTANCE.md).
