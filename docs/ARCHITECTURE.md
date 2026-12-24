<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# BIMopen Versions architecture

Status: target architecture; implementation is in progress. Initial storage evidence is recorded in [Implementation status](IMPLEMENTATION.md). Rust is selected for BIMopen Versions-owned implementation. Storage, transport, consensus dependencies, and adapter fidelity profiles are still subject to qualification. See [open contracts](OPEN-QUESTIONS.md).

## Independent engine and clients

BIMopen Versions is an independent Rust core library with a CLI and an optional persistent local service. BIMopen is the first client; another application or an operator can use BIMopen Versions without BIMopen. Format adapters expose explicit capabilities rather than promising identical editing semantics for every format.

```text
 BIMopen editor       Other editors/plugins        Operator/automation
       |                     |                           |
       +----- Rust API / versioned IPC ---------------- CLI
                             |
               Per-machine repository owner
                             |
      +----------------------+---------------------+
      |                      |                     |
 Common Rust core      Format adapters       Job scheduler
 history, refs         identity, schema      derived computation
 signatures, review    diff, merge           bounded work queues
 sync and recovery     validate, export      untrusted results
      |                      |                     |
      +----------------------+---------------------+
                             |
        Immutable content + local working materialization
                             |
             Other complete replicas / USB bundles
                             |
        Shared authority: 3 or 5 configured voters
        Local work: available without shared quorum
```

An optional web client is a deferred design option, outside the current implementation goal. The user requested discussing it again only after that goal is reached. It should expose history, branches, record differences/conflicts, integration requests, comments and permissions through the same Rust engine and authenticated local-service API. A workstation or a dedicated node may host the service for LAN/WAN access; opening a browser must not make native offline work depend on shared-service availability. Browser-native offline storage needs separate design and qualification. Format adapters supply any model geometry/previews for a 3D viewer; the core stays format-independent. The web client, HTTP/WebSocket API and remote deployment are not implemented by this plan.

The local service is a process role, not a mandatory central BIMopen server. A workstation may host an editor, a replica, a voter, and a worker at once. CPU and storage availability may guide worker scheduling and reserve selection; they cannot independently grant voting authority. A shared membership change requires the current authority's safe transition procedure.

## Common core and adapters

The common core owns immutable records/content, revision DAGs, branch references, transaction identity, generic record-level three-way comparison and integration, signatures, authorization and audit evidence, review records, delivery manifests, network/USB replication, and authority domains. The adapter owns native interpretation: identity claims and their limitations, typed properties/references, schema and dependency rules, coherent native changesets, optional model validation, descriptions and import/export. The [versioned adapter contract](ADAPTER-CONTRACT.md) defines this boundary, conformity targets and historical-reader safeguards.

Its initial portable interface, conformance harness and opaque adapter are implemented. BIMopen exposes raw contract record views and its existing sessions use shared core ownership/leases. Portable whole-record decisions now share one core classification/selection kernel across the complete and delta adapter paths. Checked advancing generic sessions and common retained-request/pair and single-model/pair writer services are implemented; native journal framing remains adapter-owned. Checked generic snapshots also expose preflighted raw record comparison under one cumulative caller context; this grants no merge or publication evidence. Incremental native candidate preparation now shares one engine across existing choice families; generic record-plan ownership is implemented for contract-managed structured models, and immutable generic candidates share its lifetime pool. All four historical integration families now share fixed-stamp completion storage services while preserving their existing codecs, parent policies and retry ordering. Both historical native rebase codecs now use one private guarded replay driver with distinct public wrappers and unchanged decision encodings.

A bounded pinned reader now discovers historical integration profiles 1–4 from actual saved data and retains their original typed interpretation. An ordinary LocalDraft generic merge/completion facade also uses the shared atomic service; complete historical normalization remains unfinished. Accepted W-01 A selects one tagged persistent workflow schema for Integration/LinearReplay with distinct typed state machines. The [portable codec and typed lifecycle](ADAPTER-CONTRACT.md#implemented-workflow-data) is implemented. The [native start reader](ADAPTER-CONTRACT.md#native-start-preparation) checks pinned branch roles, selected history and exact root declarations. The [guarded native genesis](ADAPTER-CONTRACT.md#guarded-native-genesis) creates the workspace and replay refs atomically, with independently verified retained lookup. The [guarded choice path](ADAPTER-CONTRACT.md#guarded-native-choices) checks exact conflict addresses and workspace history. The [retained choice candidate path](ADAPTER-CONTRACT.md#candidates-from-retained-choices) verifies the complete set and prepares the exact model candidate. The [atomic Integration completion](ADAPTER-CONTRACT.md#atomic-native-integration-completion) publishes the two-parent model and terminal workspace together. The [native LinearReplay path](ADAPTER-CONTRACT.md#native-linearreplay-applyskip) advances the candidate and guarded mapping, or records an empty step without a model revision. The [guarded replay publication](ADAPTER-CONTRACT.md#guarded-native-replay-publication) atomically moves the source ref and retains the exact event and Published workspace. The [guarded cancellation](ADAPTER-CONTRACT.md#guarded-native-workflow-cancellation) closes an active or ready workspace and preserves its model refs. The [explicit structured CLI](STRUCTURED-WORKFLOW-CLI.md) uses those native APIs across independent invocations. The choice adds no user/branch/discipline restriction and preserves separately gated historical/default migration. New unrelated features remain stopped during that work.

Three support levels must be advertised separately:

1. Opaque versioning of complete source files and dependent resources. File-level conflicts may require choosing or externally merging versions.
2. Object/property versioning with qualified identity and semantic merge rules for a declared subset.
3. Live editor integration using durable operation boundaries and an editor API/plugin. Reading a file format alone does not provide this capability.

Unsupported data must be preserved under a qualified rule, rejected explicitly, or retained as opaque content. Converting every source to a mesh would discard authoring semantics and is not the common data model.

| Adapter | Initial design boundary and identity risks |
|---|---|
| BIMopen | Native transactions, stable application IDs, types, hosts, constraints, and resource closure. Replicate semantic changes, not redb pages. |
| IFC | GlobalId applies to IfcRoot-derived entities; auxiliary graph entities also need identity. STEP instance numbers are not universal IDs across arbitrary exports. A Native IFC profile can preserve numbers under a strict editor contract; arbitrary re-export requires reconciliation. IFC cannot reconstruct missing source authoring history. |
| OBJ | Vertex/face indices and group names are not durable object identity. Preserve MTL files and textures. Start conservatively with whole mesh/object conflicts; topology-aware integration requires a separate profile. |
| glTF/GLB | Array indices and names are not durable identity. Application IDs in extras or sidecars require a preservation contract. Preserve or explicitly reject unsupported extensions, skins, and animations. A visual asset is not automatically a BIM model. |
| DWG/DXF | Share a typed CAD domain where appropriate but use separate qualified codecs. Handles are scoped to drawings; session ObjectIds are not global IDs. Divergent clones can allocate the same new handle to different objects. Persistent identity, correspondence and reference rewriting require an explicit adapter/host policy; the core does not invent them. |

The CAD profile must include blocks, layers, styles, dimensions, associations, and external references as dependencies. Pin Xrefs by resource revision and placement, rather than resolving an uncontrolled latest path. Unknown proxy objects must not disappear silently. Begin with a declared DXF subset, then qualify required DWG versions and writing fidelity. Repeated DWG-to-DXF conversion on every synchronization is not an assumed lossless transport.

BIMopen Versions-owned adapters are Rust. External codecs and bindings require explicit dependency, license, portability, and fidelity review. Necessary host-specific glue is a separate design decision; it does not change the core language.

## Source authority and import/export

Retain imported raw bytes and resources as provenance. For qualified semantic editing, the typed repository revision is the authority; native exports are derived deliverables identified by revision, adapter version, and settings. Reimporting an externally changed export creates a proposed snapshot for reconciliation. It must not silently create a second independently authoritative model.

Export qualification must distinguish semantic preservation from byte-identical reconstruction. Retain exact issued delivery bytes when those bytes matter. External references, coordinate systems, units, fonts, and textures belong in the declared closure or in explicit unavailable-dependency diagnostics.

## One writer per local repository

The [supervised editor protocol](EDITOR-STDIO.md) implements one persistent
LocalDraft owner for a parent process through inherited pipes. It reuses the
native repository lock and serves bounded reads, comparisons, incremental
record batches and exact receipt recovery. It can export a revision offer
to a separate SSH transfer process and admit its completed delta while
keeping the working branch and edit session in place. Explicit editor
integration uses the same persistent workflow as the CLI and closes an
outdated edit baseline only after fresh finalization. One bounded local
worker serves cancellable comparisons of exact revisions while the
owner continues processing requests. Authenticated multi-client
delegation and broader asynchronous native jobs remain target behavior.

Exactly one embedded owner or local service owns repository mutation at a time. CLI invocations delegate through authenticated local IPC while that owner is active. When no owner is running, a standalone CLI may acquire the repository lock, complete recovery, perform its operation, and release ownership. Two independent processes must not mutate a redb-backed repository concurrently by assuming the database solves ownership and cross-file consistency.

The editor uses the library directly or communicates with the persistent owner. Live interaction must not launch a new process and reparse an entire IFC file for each mouse movement. Send bounded changesets and content roots. Long imports, geometry generation, comparison, and export jobs are asynchronous, cancellable where safe, and identified by immutable inputs.

Rust's native ABI is not a stable cross-language binary API. A C ABI or versioned IPC can support other hosts if needed; their compatibility and memory ownership rules must be specified before adoption.

The CLI contract needs versioned structured output, documented exit/error codes, separate machine output and progress diagnostics, capability discovery, idempotency keys, explicit durability acknowledgments, and explicit candidate-versus-publication actions. Diagnostics must avoid credentials. A command-line author name is metadata, not identity proof.

IPC endpoints use local permissions and authenticated sessions and are not exposed to the WAN by default. The service signs service actions with its own identity or an explicit delegation; it must not impersonate a designer. User signing and key access remain separate from repository ownership.

## Complete disk replicas, bounded active memory

A complete replica retains required shared history and resource closure through its verified synchronization point. It need not load the complete model, every historical state, or every derived mesh into RAM. Work areas and dependency indexes select active data while immutable content and indexes remain on disk.

The implemented [native inventory](REPLICA-INVENTORY.md) and [paired read-only difference](PAIRED-REPLICA-INVENTORY.md) expose verified storage observations after complete opening work. [Resumable local archive transfer](RESUMABLE-TRANSFER.md) and explicit [cache maintenance](TRANSFER-CACHE-LIFECYCLE.md) manage transport artifacts independently of project authority. The [SSH transfer](RESUMABLE-TRANSFER.md#fetch-a-prepared-artifact-over-ssh) fetches a prepared archive, delta or event over an authenticated connection. A [configured branch](RESUMABLE-TRANSFER.md#negotiate-a-model-delta-over-ssh) also supports on-demand model delta negotiation. A [published checkpoint](RESUMABLE-TRANSFER.md#create-a-complete-replica-over-ssh) bootstraps a new complete LocalDraft replica. The transport paths reuse the verified local cache. [One synchronization pass](RESUMABLE-TRANSFER.md#synchronize-a-remote-branch-over-ssh) observes a configured branch and retains verified updates separately from working branches. A [foreground watcher](RESUMABLE-TRANSFER.md#watch-a-remote-branch) repeats the pass with bounded backoff and optional reuse of a leased SSH session. Delegating watcher intake to the running editor owner, sparse native intake and shared completeness policy remain separate work.

Use persistent content roots, incremental indexes, deduplication, bounded queues, backpressure, and incremental dependency invalidation. Hashing, signing, and sending a small edit must not quietly scan one million objects. An external monolithic file import may still cost O(N); O(k) updates require editor deltas or another incremental source contract. Full-history growth also requires measured disk budgets, independent backups, and explicit capacity warnings.

Geometry caches are disposable, versioned by inputs and algorithm, and never the only copy of authoritative work. A worker's input hash does not prove its output is correct. Check results according to the job's trust and delivery policy before publication. Distributing work cannot repair a globally rebuilding geometry kernel by itself.

## Network and failure boundaries

Separate content transfer from control-plane decisions and local modeling. LAN discovery and WAN contacts/relays help reach peers but do not prove identity or admission authority. A supported relay deployment must exist when direct connections cannot work; an architectural possibility is not operational availability.

A shared authority group has 3 or 5 voters. Loss of its quorum prevents new confirmations in that domain but must not prevent autonomous branches, peer sharing of those branches, local export, or later merge/rebase. Workers cannot manufacture a replacement majority. Permanent loss of the original majority requires the explicit recovery design in C-04.

All parsers and bundle importers process untrusted input with size, nesting, allocation, decompression, and reference limits. Validate in staging before changing roots. A project must not install or execute a plugin simply because its contents request one. Cryptographic verification, authorization, data validity, and geometry safety are separate checks.

See the [specification](SPECIFICATION.md), [acceptance scenarios](ACCEPTANCE.md), and [design supplements](DESIGN-NOTES.md).
