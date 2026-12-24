<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# BIMopen Versions specification

**Date:** 2026-10-23. **Status:** English working specification; implementation is in progress and product qualification is pending.

BIMopen Versions is an independent version-control and collaboration engine for structured models and assets. BIMopen is its first intended client. BIMopen Versions-owned core, CLI, local service, and format adapters will be implemented in **Rust**. Maintained code, comments, documentation, tests, CLI messages, and commit messages are in **English**. Original BIMopen Versions work is licensed under **AGPL-3.0-or-later**, matching BIMopen; third-party sources retain their own terms.

This English edition preserves every numbered requirement of the previous v0.2 baseline. Supplementary proposals are recorded separately in [Design notes](DESIGN-NOTES.md). No ambiguity is declared resolved by translation. [Open questions](OPEN-QUESTIONS.md) remains part of the implementation brief. Acceptance scenarios are specified in [ACCEPTANCE.md](ACCEPTANCE.md). Partial implementation evidence is recorded in [Implementation status](IMPLEMENTATION.md); the complete acceptance suite has not yet been executed.

## Goals and invariants

Support projects with 100,000, 500,000, and 1,000,000 objects, subject to qualification on heterogeneous models. Provide early live collaboration and later protected integration, complete local replicas, retained history, offline work and delivery, and recovery through network or physical transfer. The working file stores its active branch state; history is separate. Computation may be distributed where beneficial.

MUST and MUST NOT describe requirements. SHOULD describes a recommendation. Qualification pending means no performance or security guarantee has yet been demonstrated.

| ID | Invariant |
|---|---|
| INV-01 | Network or quorum loss MUST NOT block modeling, local saving, or export of available data. |
| INV-02 | Missing quorum MUST NOT be bypassed by falsely confirming an update to the original shared branch. |
| INV-03 | Every participant MUST retain a complete shared-repository replica through its verified synchronization point. |
| INV-04 | The working file MUST NOT be required to embed every branch and historical revision. |
| INV-05 | Content synchronization MUST NOT automatically merge divergent branches. |
| INV-06 | Integration MUST NOT silently overwrite a concurrent change. |
| INV-07 | Merge, rebase, logical branch deletion, and ordinary compaction MUST NOT lose retained historical revisions. |
| INV-08 | Every delivery MUST identify an immutable reconstructible revision. |
| INV-09 | Identical resources and data SHOULD share content rather than be duplicated per revision or branch. |
| INV-10 | BIM correctness, human approval, and technical consensus MUST remain distinct responsibilities. |

A disconnected replica cannot know updates made elsewhere. The UI must show the verified synchronization boundary rather than claim unknown freshness.

## System topology

```text
                   LAN / WAN authenticated transport
         +----------------------+----------------------+
         |                      |                      |
   +-----v------+        +------v-----+          +------v-----+
   | Node A     |        | Node B     |          | Node C     |
   | editor     |        | editor     |          | editor     |
   | full copy  |        | full copy  |          | full copy  |
   | voter      |        | voter      |          | voter      |
   | worker     |        | worker     |          | worker     |
   +------------+        +------------+          +------------+
         |                                             |
   +-----v------+                               +------v-----+
   | Node D     |                               | Node E     |
   | full copy  |                               | full copy  |
   | worker     |                               | worker     |
   | reserve    |                               | reserve    |
   +------------+                               +------------+

   Stable control group: 3 voters (quorum 2), or 5 voters (quorum 3).
   Reserves require authorized quorum-confirmed promotion and catch-up.
   All nodes may edit and offer compute; these roles do not grant votes.
```

For a partition with A+D+E on one side and B+C on the other, A has one original vote and cannot recreate the original quorum by promoting D and E. A+D+E may work in an autonomous domain while B+C can confirm the original shared branch. Reconnection transfers both histories before controlled reconciliation. A single node can continue locally.

## Data and working files

Logical storage layout; physical names and implementation remain open:

```text
Project/
  work.bimopen                 active BIMopen working state
  repository/
    manifest                   project identity and repository version
    refs/                      branches, deliveries, retained history roots
    objects/                   immutable content, with packs where appropriate
    history/                   revisions, transactions, provenance
    collaboration/             comments, reviews, decisions
    security/                  public identities, attestations, signed policies
    resources/                 authoritative shared assets
    recovery/                  durable local recovery data
  local/
    indexes/                   rebuildable indexes
    geometry-cache/            rebuildable derived geometry
    session/                   local UI state
```

This does not require one file per element. Packed storage and indexes must support the target scale. Other adapters have their own working formats. A resource closure may span several files without embedding history in each one.


## Data, identity, and complete replicas

**DAT-01.** The BIMopen working file MUST contain the current state required by the active branch, including types, levels, and settings. It MUST NOT contain a complete copy of every revision and every other branch.

**DAT-02.** The working file MUST identify the project, branch, and reference revision. Durable local changes not yet grouped into a named revision MUST be recoverable. The repository and durable local journal are authoritative; the working file is a recoverable materialization, not a second independent source of truth. See DUR-01 through DUR-04.

**DAT-03.** Resources MAY be external to the working file if they are available in the local repository through stable identities. An export described as self-contained MUST include or embed those resources.

**DAT-04.** Repository references MUST be portable. Moving a project folder to another computer MUST NOT depend on its original absolute path.

**DAT-05.** Every complete replica MUST include all published branches, retained revisions, authoritative resources, and project collaboration data within its full-access scope. Completeness MUST be verifiable against a known synchronization point.

**DAT-06.** Offline changes and unpublished local branches are exchanged when published or explicitly transferred. Other devices are not assumed to know them beforehand.

**DAT-07.** Indexes, tessellations, temporary images, and GPU caches are not mandatory authoritative replica contents. The application MUST be able to rebuild them locally.

**DAT-08.** Complete storage on disk does not require complete loading into RAM. Loading, regeneration, and display MUST be selective without making the repository replica incomplete.

**DAT-09.** Projects, branches, elements, transactions, revisions, comments, and deliveries MUST have stable identifiers suitable for concurrent offline creation. Existing local numeric IDs require mapping or evolution.

**DAT-10.** References between elements MUST preserve their identity through copying, synchronization, and merging. Names and positions do not define element identity.

**DAT-11.** Immutable content SHOULD be identified by cryptographic hashes and canonical encoding. Canonicalization MUST be specified before hashes are used as revision identities.

**DAT-12.** Private keys and device credentials MUST NOT be replicated as project content. Copying a repository does not transfer its original owner's personal identity.


## Transactions, revisions, and retention

**VER-01.** A transaction MUST be atomic with respect to authoritative state. A new wall cannot be confirmed while its associated opening updates are lost.

**VER-02.** Historical reconstruction MUST NOT depend solely on an executable command name. Sufficient data MUST be retained to reconstruct results after software evolution.

**VER-03.** Revisions MUST be immutable and linked to parents. A merge MAY have multiple parents. Branches are revision references, not independent full copies of all content.

**VER-04.** All revisions and durable BIM operations required by the history policy MUST be retained, including revisions superseded by rebase and revisions on closed or logically deleted branches.

**VER-05.** Cursors, presence, and drag previews MAY be ephemeral. The boundary between a preview and a durable operation MUST be explicit. Grouping events into readable commits MUST NOT delete required durable events.

**VER-06.** Compacting technical logs and storage packs MUST NOT delete project history. The consensus log and recovery journal do not replace design history.

**VER-07.** Storage exhaustion MUST NOT silently delete revisions or produce false completeness claims. Physical storage availability remains necessary for new durable writes.


## Open collaboration, protected branches, and review

**COL-01.** Multiple users MUST be able to work on the same shared branch. Valid confirmed transactions are distributed without requiring a pull request for every operation.

**COL-02.** Local interaction SHOULD display the user's provisional changes immediately and distinguish pending confirmation, acceptance, and conflict. Local clock time alone does not determine which concurrent change wins.

**COL-03.** The official branch MUST support protection. Users work on proposal branches, which MAY also support live collaboration, and submit pull requests.

**COL-04.** Moving between open and controlled phases MUST change integration policy without losing history or converting prior changes into an incompatible format.

**COL-05.** Approvals MUST identify an exact revision and candidate, destination, base, and validation context. New revisions or a different integration MUST follow an explicit reassessment policy; approvals cannot implicitly cover different content.

**COL-06.** Comments MUST support project, branch, revision, element, property, and viewpoint anchors. They MUST NOT rely exclusively on generated triangle indices.

**COL-07.** Discussions and their evolution MUST survive element deletion and branch rebase. Original anchors remain inspectable; any reattachment MUST be explicit.

**COL-08.** Edit, approval, and delivery permissions MUST be separate. Machine voting does not approve the design merits of a variant.


## Consensus, election, and reserves

**CON-01.** Each stable consensus group MUST have three or five voters. The initial implementation SHOULD use one control group per project. Further consensus partitioning requires a specification for cross-partition transactions.

**CON-02.** Other nodes MAY be non-voting replicas and workers. The number of complete copies and compute nodes is not limited by the voter count.

**CON-03.** Confirmation on the shared branch MUST follow an existing qualified consensus protocol. Counting the peers currently visible to each node is insufficient.

**CON-04.** After leader failure, surviving voters MUST be able to elect a coordinator when protocol conditions permit. Election is distinct from promoting a reserve.

**CON-05.** A reserve MUST have its own identity, authorization, and adequately synchronized state before promotion. The current configuration's quorum MUST confirm reconfiguration.

**CON-06.** A removed node returning to the network MUST NOT automatically regain its former vote. It follows current membership.

**CON-07.** Reconfiguration MAY temporarily overlap configurations as required by the protocol. The stable three-or-five limit MUST NOT prevent a safe transition.

**CON-08.** Reserve selection SHOULD consider stability, synchronization, network, disk, and availability. Variable compute load guides jobs, not arbitrary voting weights. Timeouts and thresholds prevent churn during brief interruptions.

**CON-09.** The initial protocol assumes authorized nodes that may stop or disconnect, not Byzantine consensus against malicious voters. Peer authentication and permission enforcement remain mandatory.


## Operation without quorum

**OFF-01.** Without quorum, modeling, local save, supported regeneration, and export MUST remain available. The application MUST NOT automatically make the project read-only.

**OFF-02.** New changes MUST be retained on an identifiable autonomous branch based on an available reconstructible revision. They MUST NOT be presented as confirmations by the original group.

**OFF-03.** Reachable nodes MUST be able to collaborate and distribute calculations on the autonomous branch. They MAY coordinate a distinct domain, but cannot claim the missing voters of the original group.

**OFF-04.** A single node MUST be able to continue. Quorum recovery MUST NOT automatically delete or replace autonomous work.

**OFF-05.** Transitions MUST preserve in-flight operations and distinguish confirmed transactions, durable local transactions, and previews. Retries MUST be idempotent.

**OFF-06.** Offline permissions and authorities MUST be defined beforehand. An authorized delivery role MAY issue from an autonomous branch under known policy, without claiming absent approvals or knowledge of unseen revocations. Admission to the shared destination is reassessed on reconnection while local work is retained. See AUT-12 through AUT-15.

**OFF-07.** Partitions may continue on divergent branches. The system does not promise official writes in every partition together with one globally consistent advancing history without divergence.


## Deliveries and reconstruction

**REL-01.** A delivery MUST freeze an immutable revision and identify at least project, revision, base, author or issuer, resources, and produced documents.

**REL-02.** Network loss MUST NOT prevent export of locally available resources. The product MUST NOT impose watermarks or blocks solely because the connection is lost.

**REL-03.** Later merges or rebases MUST NOT retroactively alter a delivered revision. Corrections create new revisions and, when necessary, linked deliveries.

**REL-04.** Dependencies required for offline delivery MUST be available: geometry resources, attachments, authorized fonts, sheet templates, and required settings. Caches are reconstructible; authoritative data is not replaceable by a cache promise.


## Synchronization and transport

**SYN-01.** Synchronization MUST transfer missing content and references without overwriting the active branch or implicitly merging divergent work.

**SYN-02.** The protocol MUST support interruption recovery, deduplication, reordered messages, duplicates, and lost acknowledgements. Applied transactions MUST be recognizable to prevent duplicate application.

**SYN-03.** A replica MUST verify the dependency closure needed for a revision and MUST NOT declare it complete when authoritative resources are missing. The implementation MUST specify resource replication policy before shared confirmation.

**SYN-04.** The same application protocol MUST operate across LAN and remote nodes. Transport MAY use direct connections, VPNs, tunnels, or relays. Local work MUST NOT require a proprietary cloud service.

**SYN-05.** Connections MUST authenticate remote nodes and protect data in transit. An IP address or machine name does not replace node identity.

**SYN-06.** Direct connectivity through NAT, CGNAT, and firewalls is not assumed. A relay is a transport component and does not automatically become the repository custodian or revision authority.


## Folders and transfer bundles

**USB-01.** The repository folder MUST be copyable and usable on another device. A consistent copy requires a closed repository or a coordinated export/snapshot; arbitrary copying during writes is not equivalent. Transient locks and caches MUST NOT bind the repository to the original machine.

**USB-02.** The product MUST create complete or incremental transfer bundles. An incremental bundle MUST identify its base, revisions, transactions, resources, and declared prerequisites.

**USB-03.** Import MUST check project identity, integrity, and dependencies, then create or update import references without overwriting the current working branch.

**USB-04.** Importing the same bundle twice MUST NOT duplicate elements, revisions, or transactions.

**USB-05.** Provenance MUST distinguish the original author from the importer or publisher. Unverifiable provenance MUST NOT appear as a verified signature.

**USB-06.** Copying only a BIMopen working file MUST be treated as a model snapshot unless it explicitly contains the data required for integration. A snapshot without a base does not promise a full historical merge.


## Merge, rebase, and collaborative undo

**MRG-01.** Comparison MUST use a common base when available and distinguish additions, modifications, and deletions. Without a common base it MUST identify snapshot import or another reconciliation procedure.

**MRG-02.** Integration units MUST preserve BIM coherence. Properties or elements MUST NOT be automatically split if that would invalidate an operation.

**MRG-03.** Integration MUST provide a preview and execute relevant checks. If the destination advances, publication MUST reassess preconditions.

**MRG-04.** Rebase MUST retain the former path through historical references and record original-to-reapplied revision relationships. Historical deliveries and approvals are not rewritten.

**MRG-05.** Conflict resolution MUST allow the local version, alternate version, or an edited solution, with consequences for dependent elements made inspectable.

**MRG-06.** Initial automatic merge SHOULD be conservative. Rules for independent properties MAY expand after correctness testing.

**MRG-07.** Undo MUST create a compensating change or another controlled equivalent. It MUST NOT restore a global snapshot that erases intervening work by others. Undo may itself require dependency resolution.


## Visual comparison

**VIS-01.** The active branch remains the editing context. Comparing another branch MUST NOT switch the branch or apply changes.

**VIS-02.** Equivalent elements MUST NOT be drawn twice. Alternate branch differences MUST support a distinct configurable color or style and a legend.

**VIS-03.** Users MUST filter differences by category, area, author, transaction, and change type, and select them for inspection, comments, or integration proposals.

**VIS-04.** Geometric equivalence tolerances MUST be defined. redb pages, triangle order, and temporary files MUST NOT define BIM identity.

**VIS-05.** Alternate representations MUST be computed in their own branch context. Neighbors may change geometry even when the element record itself is unchanged.


## Distributed work

**JOB-01.** Every authorized installation MUST be able to offer compute capacity regardless of voter role. Consensus and scheduling are separate modules.

**JOB-02.** A job MUST identify source data, revision or dependencies, algorithm version, parameters, quality, and required resources. It MUST NOT run against an unidentified latest model.

**JOB-03.** Results MUST identify actual dependencies and MUST NOT be published as current when stale. Worker errors, delays, and loss MUST permit retry or reassignment.

**JOB-04.** Scheduling SHOULD consider CPU, RAM, GPU where relevant, local load, network, and data locality. Configurable limits MUST keep the participant's editor responsive.

**JOB-05.** Previews and immediate interaction SHOULD remain local when distribution costs more than execution. Initial candidates include substantial reusable independent geometry, sections, sheets, and broad checks.

**JOB-06.** A worker geometry result MUST NOT automatically become an authoritative BIM revision. Design data and derived results remain distinct.


## Scale and performance qualification

**SCL-01.** Qualification MUST include heterogeneous 100k, 500k, and one-million-object models, separately describing records, instances, parts, unique triangles, resources, and dependencies.

**SCL-02.** An ordinary change MUST primarily transfer transactions and missing content, not the entire database. Full initialization and recovery are separate resumable paths.

**SCL-03.** Regeneration SHOULD be limited to affected elements and dependencies. Additional compute nodes are not a substitute for eliminating global quadratic loops.

**SCL-04.** Branch switching and comparison SHOULD reuse valid content and caches without loading every revision into working memory.

**SCL-05.** The product MUST measure local feedback, shared confirmation, view update, and job completion separately. WAN quorum latency MUST NOT be confused with mouse response time.

**SCL-06.** Measure median and p95, peak RAM/VRAM, history growth, transferred bytes, lagging-replica recovery, and multi-user performance. Numeric budgets and reference hardware MUST be qualified before claiming commercial one-million-object support.


## Identity, signing, permissions, and provenance

**AUT-01.** Verified authorship MUST come from a trustworthy UserId-to-credential binding, not an event's self-declared name or email.

**AUT-02.** Each user on a device MUST have a distinct signing credential. Users sharing a PC do not share a signing credential; one user on several PCs has separate credentials linked to one UserId.

**AUT-03.** Node and worker credentials MUST be separate from user action credentials. An authenticated node is not automatically authorized to sign or approve as a person.

**AUT-04.** Enrollment MUST create a verifiable attestation from an authorized project or organization authority. Bootstrap MUST establish a trust root verified through a trusted channel. Importing a repository does not make an arbitrary self-declared root trustworthy.

**AUT-05.** Private keys MUST remain outside the repository, protected by a qualified platform credential store or equivalent. Session locking and idle-key protection MUST be provided. Passwords and private keys MUST NOT appear in logs.

**AUT-06.** Offline modeling MUST support an enrolled credential unlocked locally, without a mandatory external service. SSO MAY assist enrollment or access, but MUST NOT be an online prerequisite for each operation.

**AUT-07.** Enrollment, new-device linking, rotation, revocation, and recovery MUST be authorized retained events. Recovery introduces a new credential without rewriting old signatures. Authority recovery requires an explicit procedure prepared before credentials are lost.

**AUT-08.** Every durable transaction presented with verified authorship MUST be signed by an attested author credential. The initial profile SHOULD sign each transaction. Signing, hashing, and canonicalization MUST use established implementations and conformance tests.

**AUT-09.** Signed content MUST identify project, collaboration domain, action type, base, changeset, and authorization context. Domain separation MUST prevent reusing a comment signature as approval or replaying a transaction into another project.

**AUT-10.** Permission checks MUST apply to the actual action and relevant consequences, not just login or connection. Editing, merging, approval, delivery, and administration MUST have separate permissions and deny access unless granted.

**AUT-11.** Policies, attestations, and administrative decisions MUST use a protected control plane. An autonomous model branch MUST NOT grant itself rights in the original domain. A quorum records authorized decisions; it does not create human authority.

**AUT-12.** The application MUST distinguish signature validity, attested identity, locally known authorization, and current shared admission. An isolated device MUST NOT claim knowledge of unseen revocations.

**AUT-13.** On reconnection, proposal admission MUST be checked against applicable destination policy. An old local timestamp does not prove a newly imported event predates revocation.

**AUT-14.** Already admitted confirmed events retain their historical evidence. New proposals with revoked, expired, or unverifiable credentials MUST be retained but MUST NOT be admitted automatically; an authorized person may need to endorse them again.

**AUT-15.** An unavailable credential MUST NOT prevent local draft preservation. Such a draft MUST be marked as lacking verified attribution and MUST NOT appear as authenticated approval. Later authorized adoption creates a new event, never a fabricated past signature.

**AUT-16.** Import MUST preserve original signed events and record the importer separately. Rebase or resolution changing signed content MUST have a new reapplicator or resolver signature and links to preserved source events.

**AUT-17.** The UI MUST distinguish original author, reapplicator, integrator, importer, reviewer, and delivery issuer. A signature cannot be transferred to changed content to preserve a displayed author name.

**AUT-18.** Approvals MUST sign the exact candidate and relevant context: source, destination, base, result, and validation profile. Publication MUST verify these conditions and update the reference conditionally on its expected version.

**AUT-19.** Sensitive actions MUST require explicit user confirmation bound to their content. Unlocking a modeling session MUST NOT authorize arbitrary approvals or role changes.

**AUT-20.** Automated operations MUST declare a service identity and, where relevant, the initiating user with verifiable delegation. Derived results MUST identify engine, worker, and dependencies without inventing a person's manual authorship.


## Audit and time

**AUD-01.** Audit MUST retain model and collaboration events, imports, merge/rebase, approvals, deliveries, enrollment, revocation, policy changes, and admission decisions. Operational logs and design audit MUST have distinct purposes and retention policies.

**AUD-02.** Client-claimed time MUST be distinct from peer-observed time and confirmed order. Local dates MUST NOT alone determine causality, pre-revocation validity, or conflict resolution.

**AUD-03.** Verifiable checkpoints and receipts MUST detect changes or rollback relative to known anchors. The system MUST NOT promise offline detection of unseen updates or prevention of all deletion on a fully compromised endpoint.

**AUD-04.** A signature demonstrates use of an attested credential, not who was physically present. Documentation and UI MUST NOT claim stronger attribution than verified evidence supports.


## Trust boundaries and protection

**SEC-01.** Admission to a complete replica MUST be treated as access to shared history. Removing a user does not guarantee remote deletion of previously received data. Future read segregation requires separate domains and another specification.

**SEC-02.** The product MUST support qualified at-rest protection for repository and resources as well as encrypted transport. Key recovery and rotation MUST preserve legitimate access without storing secrets in the repository.

**SEC-03.** Voters and promotion candidates MUST belong to the administered trust boundary. A full replica and spare CPU do not automatically authorize voting. The initial model is not Byzantine-fault-tolerant.

**SEC-04.** Fault domains and identities MUST be documented. Duplicate processes on one machine are not independent failures. Stale coordinators and workers MUST be fenced using protocol-consistent versions or epochs.


## Durability and recovery

**DUR-01.** A locally saved acknowledgement MUST follow durable storage of the authoritative journal and required content. Updating the working file MUST be idempotent and recoverable from the repository after a crash.

**DUR-02.** Publishing a revision reference MUST be atomic with respect to authoritative structures. Independent files MUST have an explicit recovery protocol; cross-file atomicity is not assumed.

**DUR-03.** Shared confirmation MUST declare durability guarantees for new authoritative resources. Initially, the confirming quorum must durably hold required resources and manifests. Alternatives require equivalent demonstrated fault guarantees. The log MAY reference hashes and manifests rather than embed every blob byte.

**DUR-04.** Completeness checks MUST be incremental and reusable for immutable content. Dependency-closure correctness MUST NOT require scanning the entire million-element model on each local edit.

**DUR-05.** A hot export MUST pin a consistent root and retain necessary packs until completion. Uncoordinated copying during writes is not a guaranteed valid snapshot.

**DUR-06.** Imports MUST use separate staging, verification, and atomic publication. Project bundles MUST NOT execute code. Size, decompression, depth, record count, memory, and time MUST have configured limits; paths, links, and references MUST NOT permit writes outside staging.

**DUR-07.** Operations MUST include backups and restore tests independent of live synchronization. Replication and retained history do not replace protection against coordinated loss, damage, or compromise.

**DUR-08.** Every platform MUST qualify actual persistence and capacity. RAM storage or browser storage vulnerable to eviction MUST NOT be presented as an equivalent complete durable replica without additional guarantees and verification.


## Incremental costs and result verification

**PER-01.** The repository MUST avoid rewriting complete state manifests or global hashes on every edit. Persistent immutable structures, indexes, and roots MUST be maintained incrementally, with cost measured against changed elements and dependencies.

**PER-02.** Signatures MUST cover defined changesets or content roots without signing every unchanged element or serializing the whole model. Signing, verification, and credential-store access costs MUST be included in collaboration benchmarks.

**PER-03.** Storage and replication MUST account for growth, budgets, packs, and deduplication. Complete retention cannot be met by silently deleting history or resources. Required capacity MUST be measured and visible.

**PER-04.** The protocol MUST provide backpressure and bounded persistent queues. Initial synchronization and blobs MUST have priorities separate from transactions and control, so a slow replica cannot exhaust leader RAM or block the UI.

**PER-05.** Distributed jobs MUST be admitted only when worthwhile and within participant budgets. Worker loss or superseded revisions MUST NOT cause uncontrolled duplicate regeneration or membership churn.

**PER-06.** Worker results MUST identify executor, inputs, and allowed engine version. Correct input hashes do not prove output correctness. Decision-relevant quantities and publication checks MUST use trusted execution and independent verification policy, not a generic worker majority vote.

**PER-07.** Merge preconditions MUST include relevant reads, writes, and invariants, including policies and indirect dependencies. A checked candidate MUST NOT be published as if an advanced destination were unchanged.

**PER-08.** The canonical profile MUST be versioned and have cross-platform vectors for numbers, units, references, absent fields, and strings. Identifier precision loss MUST NOT occur; non-finite or ambiguous values require rejection or explicit rules. Hashes and signatures MUST NOT depend on random map order or incidental memory serialization.

## Transaction and revision content

A durable transaction identifies project, branch/domain, unique transaction ID, author, observed base or preconditions, added/changed/deleted elements, global settings changes, required resources, schema interpretation, and an operation message or design reference. Atomicity follows the domain operation, not arbitrary record boundaries.

The proposed signed envelope includes a profile version, action kind, project and domain IDs, branch and transaction IDs, base or parent references, read/write preconditions, changeset and resource roots, UserId, credential ID, originating NodeId, SessionId, policy reference, claimed time, optional sequence/context, and source-event references. The signature is excluded from the signed body. This is a profile proposal, not a finalized wire schema; C-02 and D-01 remain open.

Import, admission, publication, and approval receipts are separate signed events. Original signed events remain immutable. A changed reapplication cannot reuse the original signature. Ed25519 is a candidate from the baseline, not a selected or qualified cryptographic implementation. Established cryptography, canonical encoding, key protection, and conformance tests are required.

| Identity | Meaning |
|---|---|
| UserId | Stable person or authorized service identity |
| UserDeviceKeyId | That user's signing credential on a device |
| NodeId | Identity of the networking, consensus, or worker process |
| SessionId | Application session with its user and node context |

Enrollment must start from a verified project/organization trust root. Recovery creates a new credential and retains past signatures. A network-authenticated computer is not proof of the person at its keyboard.

## Minimum merge and comparison behavior

Supported operations are merge with preserved parent histories; rebase with retained source paths and mappings; selective integration including dependencies; and historical restoration through a new change or branch. Merge resolution must address:

- concurrent edits to the same coherent geometric group;
- delete-versus-modify and deleted hosts with new or modified hosted elements;
- type edits combined with affected instance edits;
- incompatible levels, placements, constraints, or global settings;
- invalid identities, missing references, and indirect invariant violations.

Different properties are not automatically independent; different elements are not automatically compatible. Ordered aggregates require domain-specific handling. An accepted data merge is not a substitute for coordination, clash checking, or human approval.

| Comparison case | Required presentation |
|---|---|
| Same identity and equivalent state | One normal representation |
| Present only in the alternate branch | Alternate geometry in comparison style |
| Same identity, different geometry | Alternate geometry distinguishable from current work |
| Same geometry, different properties | Selectable indication and property comparison |
| Missing from the alternate branch | Absence indication without deleting active work |
| Distinct identities overlapping geometrically | Distinct objects, no automatic identity fusion |
| Indirect changes from neighbors or shared dependencies | Explainable derived difference in the correct branch context |

Visual equivalence tolerances must not silently replace canonical data equality or identity. Comparison must be understandable without relying on color alone.

## User-visible operation states

```text
Preview -> locally durable -> replicated to reachable peers -> admitted/confirmed
                    |
                    +-> autonomous work when original quorum is unavailable
                    +-> pending or conflict when destination checks are unmet
```

This is an explanatory state sketch, not the completed state machine. Replica progress, branch following, integration, publication, disciplinary consumption, and delivery must not be conflated. See C-01.

## Implementation boundary and open decisions

The current BIMopen journal is a latest-unsaved-state recovery mechanism, not the required revision history. The existing blob mechanism needs a complete resource lifecycle. redb may remain local persistence; raw database pages must not be treated as collaborative semantic transactions.

Git on canonical content, a native object repository, or a qualified combination remain backend options. Rust is the selected implementation language; storage, consensus, transport, canonical profiles, and compatible dependencies are still implementation decisions. They must preserve requirements rather than redefine them.

The first version must not promise universal geometric merge, Byzantine consensus, conflict-free operation after arbitrary partitions, or durable writes without storage. It must demonstrate retention at every acknowledged durability level, visible divergence, and local operation without network or quorum.

The implementation sequence is repository/identities and recovery; semantic integration; live collaboration; consensus and autonomous continuity; visual review/deliveries; and qualification of scale and distributed jobs. Incremental regeneration and identity/dependency contracts must be designed from the start.

See [Architecture](ARCHITECTURE.md), [Open questions](OPEN-QUESTIONS.md), [Design supplements](DESIGN-NOTES.md), and [Acceptance scenarios](ACCEPTANCE.md). Supplemental proposals remain proposals; qualification scenarios remain unexecuted.
