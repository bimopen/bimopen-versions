<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Implementation status

Updated 2026-10-23. The implementation goal is a stable, reliable, performant collaboration and version-control engine. This document records delivered behavior and remaining work; the initial storage foundation is not completion of the product.

## Implemented foundation

- Rust workspace with an independent `gitb-core` library and `gitb` CLI, licensed AGPL-3.0-or-later.
- Portable 128-bit identifiers, strict lowercase textual encoding, canonical binary content and SHA-256 identities, known-answer vectors.
- Deterministic immutable model trees with incremental path copying and linear initial bulk construction. Model versions share unchanged content.
- Native packed transactional storage with immutable local revisions, parent history, local branches, and historical point reads.
- Conditional branch updates, whole-changeset atomicity, exact element preconditions, and project-scoped idempotent transaction retries.
- Immediate local database durability; exclusive native repository ownership; directory relocation without absolute-path dependencies.
- Configurable changeset limits, CLI input byte bound, content hash checks, explicit unattributed-draft receipts, and capability reporting.
- Full structural inspection with disk-backed reusable summaries, dependency-closure and receipt validation, and explicit work budgets.
- Pinned canonical full-history backups, known-checkpoint matching, staged restore into a new repository, and protection against replacing existing destinations.

- Portable Ed25519 signing/provider boundaries, signed credential controls, immutable typed actions, exact-context confirmations, and public evidence inspection against caller-pinned trust. See [identity and actions](IDENTITY-AND-ACTIONS.md) for the separate historical, presented-policy, and shared-admission boundaries.

No supplied name, email, machine address, or local path is accepted as verified authorship. This layer preserves drafts while the credential and admission systems are being built.

## Executed checks

Local Linux x86-64 checks use Rust 1.99.0. After integrating the identity foundation, the complete workspace suite passes 94 tests, with one subprocess helper intentionally ignored and invoked by its parent crash tests. The portable no-native-storage suite passes 53 library tests plus six dossier integration tests:

- Workspace unit and integration tests for history, branch isolation, canonical identity, deterministic tree shape, randomized edits against an ordered-map reference, empty-versus-absent values, retries, conflicts, rollback, limits, and concurrent conditional writers.
- Subprocess termination before commit and after a durable commit; reopened data and idempotent retry identity verified. The ignored subprocess-worker function is invoked by these parent tests, not an omitted acceptance scenario.
- Stored payload corruption detected by content hashing.
- A corrupted retry index cannot acknowledge a missing or mismatched revision; idempotent receipts verify their immutable revision context without scanning the model.
- Synthetic backend injection of capacity/write and flush failures: no local-durable receipt is emitted when persistence fails. These tests are not physical power-loss qualification.
- Malformed canonical headers, optional tags, truncated data, oversized lengths, and trailing bytes are rejected.
- CLI end-to-end draft creation/read/retry, error-channel behavior, malformed requests, and explicit unimplemented capabilities.
- Ed25519 known-answer vectors, strict signatures/keys, faulty-provider rejection, signing-session lock/expiry, signed control confirmation, role and domain isolation, historical revocation, policy ancestry, exact action/approval binding, dossier trust/checkpoint checks, and CLI public-evidence inspection.
- Formatting and Clippy with warnings denied.
- Independent backup/restore, retained resources and branches, byte-identical re-export, and a save accepted concurrently with a pinned backup.
- Recomputed-checksum hostile archives, unsupported content, duplicate rows, missing dependencies, malformed branch names, and partial-output cleanup.
- Cross-checks of the portable core for WebAssembly and of the workspace for Android ARM64 and Windows GNU. These are compilation checks, not device/runtime qualification.

The [initial CI run](https://github.com/atsanna/gitb/actions/runs/39923421066) passed native Linux, Windows, and macOS formatting/lint/tests plus WebAssembly, Android ARM64, Windows GNU, FreeBSD, and iOS library checks for commit `5528f91`. The [maintenance CI run](https://github.com/atsanna/gitb/actions/runs/39926730096) also passed all five jobs for commit `a2ef66e`, including snapshot tests on all three native systems. Later changes require their own verification. Platform-specific filesystem, credential, suspend/resume, and power-loss behavior still require qualification.

## Scale evidence

The [synthetic measurement report](benchmarks/local-store-2026-10-23.json) records 100k, 500k, and 1M opaque 16-byte records, initial load, twenty single-record edits per size, peak process memory, and database footprint. Each edit verifies the edited value and the retained initial value. The benchmark is reproducible with:

```sh
cargo run -p gitb-core --release --example local_scale -- 1000000
```

This measures the local repository's incremental costs. It does not qualify heterogeneous BIM geometry, editor integration, view calculation, full history growth, network replication, signatures, or concurrent collaboration. Numeric production budgets and reference hardware remain D-10 work.

The [maintenance measurement report](benchmarks/maintenance-2026-10-23.json) measures full graph inspection, backup, restore, and canonical re-export at the same three record counts, with eleven retained revisions. This is still synthetic storage evidence, not heterogeneous BIM or long-history product qualification.

## Acceptance evidence boundaries

| Requirement area | Current evidence | Remaining scope |
|---|---|---|
| AUT-01 through AUT-19 (partial foundation) | Signed attestation chains, separated user/node/service roles, immutable typed intent, exact confirmations, historical attribution, later presented-policy checks, and caller-pinned public evidence inspection. | Protected credentials, authenticated enrollment/recovery, durable signed repository integration, quorum ordering, transport identity, full audit and authentication acceptance qualification. |
| DUR-05, AT-35 | A concurrent save is accepted while a backup retains its pinned older read view. | Future external pack retention, application materialization, and physical power-loss qualification. |
| DUR-06, AT-36 | Bounded regular-file parser; checksum, checkpoint, ordering and complete graph checks; staging before publication; hostile and truncated archives rejected. | Authenticated transfer, resumable/import workflows, and future profile data. |
| DUR-07, AT-45 | Restore after deleting the source test repository; historical resource and receipt retention; canonical re-export match. | Browser persistence, full application assets/adapters, recovery administration, and long-history/platform qualification. |
| DAT-05, SYN-03 | Full closure of the implemented local-profile snapshot, including history outside branch heads. | Verified remote synchronization boundaries and all future shared collaboration/security tables. |

No complete shared-collaboration acceptance scenario is certified by these local-profile checks.

## Remaining implementation sequence

1. Complete storage hardening: interrupted-staging recovery, physical power-loss and filesystem capacity qualification, versioned materialization, further fault tests, and bounded portable persistence interfaces. Integrity inspection and independent snapshot backup/restore are implemented for the current local profile.
2. Integrate the implemented portable identity/action foundation with protected platform providers, durable signed history, admission, enrollment/recovery, and audit anchors. Existing tests cover local attestation, revocation history, and exact-context approval signatures; they do not qualify the complete authentication workflow. Preserve unsigned drafts without inventing attribution.
3. Implement qualified typed adapters, coherent changesets, dependency closure, persistent conflicts, semantic three-way integration, rebase provenance, staging, revert, workspaces, and property history.
4. Implement bounded streaming bundles, incremental synchronization, authenticated encrypted transport, replay protection, resumable transfer, and explicit complete-replica checkpoints.
5. Implement persistent local service/IPC and live branch following with the C-01/C-02 state and signature contracts.
6. Integrate qualified consensus for stable 3/5-voter domains, safe reserve promotion, autonomous continuation, bootstrap transitions, and permanent-majority-loss recovery.
7. Implement review/comments, immutable deliveries, publication/consumption, visual comparison, distributed job fencing and verification, and native application integration.
8. Complete the platform, heterogeneous-model, long-history, security, disaster-recovery, and performance qualification matrix. Execute acceptance requirements rather than inferring success from storage benchmarks.

The four C ambiguities and ten D contracts remain tracked in [Open questions](OPEN-QUESTIONS.md). The experimental [local draft profile](LOCAL-STORE-PROFILE.md) specifies only a subset of local foundations and must not silently become a public shared protocol.
