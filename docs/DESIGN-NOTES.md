<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Design supplements

These proposals consolidate the Git comparison, collaboration workflow review, multiformat discussion, and ifc-git research. They supplement the inherited [requirements](SPECIFICATION.md); they are not implemented features or newly completed contracts. Detailed original evidence remains under local reference material described in [References](REFERENCES.md).

## Seven daily Git workflows to finish

The WF labels below are navigation labels added by this English consolidation; they do not replace baseline requirement IDs.

| Label | Workflow | Required design work |
|---|---|---|
| WF-01 | Selective preparation/staging | Prepare coherent changes and their dependencies. Locally durable draft work is distinct from a published commit. Excluding an already shared operation cannot make it private again. |
| WF-02 | Revert and redo | Compensating changes preserve published history. Define selective revert, merge-parent selection, redo, and host/type dependencies without erasing later valid work. |
| WF-03 | Drafts and workspaces | Store drafts with their bases and branches; support separate working views, locks, and cache budgets with deduplicated content. |
| WF-04 | Property and element history | Index causes and provenance, separating original author, importer, resolver, and derived changes. A last-modified name alone is insufficient. |
| WF-05 | Interrupted integration | Persist, resume, or abort merge/rebase safely after crashes. Preserve originals and mappings. Branch names are not stable identities; do not silently move an unrelated local branch. |
| WF-06 | Recovery and integrity inspection | Retain reflog-like recovery roots, validate DAG and resource closure, and inspect damaged content before repair. Local reference logs are not the shared audit trail. |
| WF-07 | Compatibility and migration | Negotiate capabilities, preserve unknown data, migrate into new content without rewriting signed history, and distinguish semantic reconstruction from exact delivery bytes. |

Bisect, reusable conflict resolutions, and comparisons between rebased series are useful later extensions. They must not be presented as delivered merely because Git provides analogous commands. Presence and reservations can reduce collisions but cannot block offline preservation.

## Collaboration workflow requirements

The design must distinguish exclusive ownership from advisory reservations, logical work areas from branches, and synchronization from publication and consumption. Offline editing must preserve work without claiming unavailable authority. Recovery is distinct from ordinary leader election. Data integration is distinct from physical coordination and design approval.

Complete local history and autonomous work improve continuity but require disk capacity, explicit divergence handling, independently qualified recovery, and usable conflict resolution. Work areas should reduce active memory without weakening full-replica retention. Signature validity, user identity, authorization, and observed admission remain separate claims.

The workflow review led to the following implementation proposals. They describe BIMopen Versions's own requirements, not comparisons with another product. No performance advantage is claimed without measurements.

The following REV proposals retain their original identifiers:

| ID | Proposed addition | Reason and qualification boundary |
|---|---|---|
| REV-01 | Separately loadable logical work areas and dependency indexes | Reduce active RAM and computation while retaining complete disk history before claiming target scale. |
| REV-02 | Presence, contention warnings, explicit temporary reservations | Reduce live collisions. Define lease scope and expiry; autonomous work cannot be erased by a reservation. |
| REV-03 | Separate work, publication, and consumption | Discipline teams choose when to adopt another team's published revision. Consuming a model reference is not merging object edits. |
| REV-04 | Federation manifest | Pin model revisions, units, and coordinates so another machine can reconstruct the same combination. |
| REV-05 | Versioned BIM coordination checks | Separate valid data integration, physical clashes, and accepted design decisions before controlled publication. |
| REV-06 | Guided failure, USB, conflict, and rejoin procedures | Preserve original bases, signatures, and work without silently replacing the original shared authority. |
| REV-07 | Complete the seven Git workflows | Resolve daily preparation, revert, drafts, workspaces, history, recovery, and compatibility before professional use. |
| REV-08 | Bound update and invalidation rates | Preserve history while coalescing display and derived computation. Every intermediate edit need not cause every peer to redraw. |
| REV-09 | Administrative actions with their own identities | Revocation, release, and recovery do not impersonate designers or rewrite their original signatures. |
| REV-10 | Capability and migration profile | Older clients and workers must not silently discard data or compute unsupported results. |
| REV-11 | Clear copy and synchronization state | Distinguish locally durable, replicated, confirmed, published, consumed, and delivered states. |
| REV-12 | Shared benchmark corpus and budgets | Measure model, history, users, network, interaction, confirmation, regeneration, and recovery separately. |

## Ideas from ifc-git and ifcmerge

The retained research snapshot inspected ifc-git, ifcmerge, and Bonsai's IFC Git integration. ifc-git was archived on July 24, 2024 and points toward integration in Bonsai. The cited code shows that native-file workflows can preserve STEP numbering for useful three-way integration under strict assumptions. Those assumptions do not hold for every arbitrary IFC re-export.

The inspected ifcmerge implementation is data integration, not a complete BIM semantic conflict system. Placement prioritization, set-like treatment of some lists, and floating-point normalization must not be copied blindly into rules for ordered geometry or signed canonical content. The Rust implementation in that snapshot did not have full feature parity with the Perl implementation. This was static inspection, not a performance benchmark.

Bonsai demonstrates history, tags, remotes, and visual differences, with experimental merge behavior. That does not supply BIMopen Versions's proposed live collaboration, voter consensus, autonomous authority domains, or user-signature system. A name and email in commit metadata do not alone prove who performed an action.

| ID | Idea to retain | BIMopen Versions adaptation |
|---|---|---|
| IG-01 | Native editor fidelity profile | Separate stable native editing from arbitrary export/reimport; advertise the actual support level. |
| IG-02 | Persistent identity reconciliation | Record mapping, collisions, deletions, and provenance rather than assuming line numbers are identity. |
| IG-03 | Structured persistent conflicts | Save resolvable conflict records, not only text conflict markers in an IFC file. |
| IG-04 | Typed integration rules | Respect ordered aggregates, placements, units, and explicit numeric policies. |
| IG-05 | Explain indirect differences | Include consequences of changed types, placements, and neighbors, with their causes. |
| IG-06 | Validate the exact candidate | Bind checks and approvals to immutable candidate roots and invalidate them when relevant inputs change. |
| IG-07 | Compare storage approaches experimentally | Evaluate Git, native, and hybrid backends with the same corpus and full history/resource requirements. |

Third-party research sources retain their own licenses. Their availability is not permission to relabel their implementation under BIMopen Versions's dual license. No such implementation is incorporated in BIMopen Versions by this documentation update.

See [acceptance scenarios](ACCEPTANCE.md) for the proposed validation and [open questions](OPEN-QUESTIONS.md) for unresolved contracts.
