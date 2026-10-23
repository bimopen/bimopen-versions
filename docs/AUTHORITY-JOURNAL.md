<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Persistent authority evidence and signed proposals

The native repository can retain signed controls and action evidence durably. This is a step toward authenticated collaboration. It does not apply signed actions to model branches, establish shared admission, or fetch the content referenced by an action. Existing draft commits remain explicitly unattributed. The separate [signed realization profile](SIGNED-REALIZATION.md) can apply exact signed opaque edits; retaining a proposal here is not that operation.

## Explicit repository upgrade

`Repository::enable_authority_journal` atomically changes the repository marker from `gitb-local-draft-v1` to `gitb-authority-journal-v2` and creates three authoritative tables. Existing objects, revisions, branch heads, request fingerprints, and transaction receipts keep their exact bytes and identities. Repeating the upgrade is safe. On profiles 3 and 4, enabling the journal validates the complete declared inventory and preserves its format. Older binaries reject the new marker, preventing them from silently ignoring the journal.

`Repository::open` requires the exact table inventory associated with the declared format. A missing journal table causes an error; a write must not silently recreate an empty table and lose the earlier evidence. Unknown tables are also rejected. Profile 1 remains readable and its backups remain restorable.

| Table | Key | Value |
|---|---|---|
| `authority_anchors` | 16-byte authority domain ID | 32-byte Ed25519 public key declaration. Project identity comes from repository metadata. |
| `authority_controls` | Domain ID plus unsigned 64-bit big-endian sequence | Exact canonical JSON serialization of `SignedControlRecord`, including its signed content confirmation. |
| `authority_actions` | Domain ID plus 16-byte action ID | Exact canonical JSON serialization of `RetainedAction`: original signed envelope and the policy head observed at first retention. |

Stored JSON must round-trip to the exact implementation serialization; reordered or otherwise noncanonical stored representations are rejected. JSON remains separate from the binary preimages signed by users and control issuers. This is an experimental storage profile, not a stable interchange or network protocol.

## Caller trust and authority updates

Every registering or writing caller explicitly provides the project/domain/root `TrustAnchor`. CLI writes require an independently expected `--project`, and reject a repository with a different project identity. A root declaration read from a restored or copied database does not establish trusted enrollment. Registering a domain cannot replace an existing root. Profiles 2/3 enforce credential-to-subject binding per domain. The explicit [credential lifecycle profile](CREDENTIAL-LIFECYCLE.md) adds permanent project-wide role/subject/device reservations, signed activation and public enrollment/rotation/recovery ceremonies. The CLI additionally requires the independent [host trust store](HOST-TRUST.md); it never trusts these repository declarations automatically. Organization-wide federation and root rotation remain future protocols.

`append_control` checks the expected predecessor, project, domain, sequence, issuer authority, signature, and content confirmation. The control and format changes use immediate native transactions. Exact replay retrieves an existing verified control identity even if later records revoke the issuer; changed content at the same sequence is rejected. Retrieving historical evidence does not perform new administration.

Policy caches are disposable and bounded. The actual database head is checked inside the writer transaction before cache reuse; failed writes cannot publish a cache advance. Ordinary new proposals at the current checkpoint do not replay all retained controls. The `*_with_checkpoint` write APIs additionally accept an independently remembered policy checkpoint and require that it occur in the verified chain inside the same writer transaction. Missing, truncated, or competing remembered checkpoints fail before any insertion or replay acknowledgment; newer extensions are accepted. The CLI always supplies its independently persisted policy floor through [host trust coordination](HOST-TRUST.md); `--remembered-policy` adds a second caller constraint. Policy-changing writes have durable pending recovery across the two stores. Direct core calls without a protected remembered checkpoint still cannot detect removal of an otherwise valid tail. A trusted root alone cannot prove global freshness.

## Proposal retention and receipts

`retain_action` verifies the immutable action against its exact historical signing-policy checkpoint. A later revocation or permission loss may deny current eligibility while the original signed evidence remains retained. Invalid signatures, mismatched actors, unknown signing checkpoints, and conflicting reuse of `(domain, action ID)` are rejected. Different action kinds or branches do not make an action ID reusable.

Receipts separately expose:

- `signed_content`: exact original signed-envelope identity.
- `retained_policy`: checkpoint when evidence was first committed; retries preserve it.
- `presented_policy` and its eligibility decision: policy known to this repository during this call.
- `durability: local-durable-proposal`, `content_closure_verified: false`, and `shared_admission: false`.

A receipt confirms durable **signed-intent evidence**. It does not confirm availability of an edit changeset, comment text, external resources, provenance sources, or worker output referenced only by hash. It does not claim the action has changed a model, passed semantic validation, been approved, or reached a quorum. The separate native signed-realization API binds verified declared payloads, resources, stable branch identities, preconditions, local policy ordering, and replay receipts in one atomic transaction. It leaves these proposal-retention semantics intact and does not establish shared admission.

An exact retry returns the original retained identity without inserting again, even after revocation. Eligibility is evaluated against the presently supplied repository state and may differ from an earlier call. A corrupted original retention checkpoint that is missing or precedes the signing checkpoint cannot be acknowledged. Model heads remain unchanged by all journal operations.

`retained_action` reads stored evidence without establishing caller trust, current authorization, or freshness. UI and integrations must preserve that distinction. Missing or unavailable credentials continue to permit ordinary unattributed local drafts; later adoption must create a new signed event.

## Bounded batch retention

`retain_actions` accepts up to 10,000 actions and 16 MiB of encoded retained rows in one transaction. Duplicate action IDs within the same input batch are rejected, including identical duplicates; retries against rows already retained in the repository are allowed. The output follows input order. An invalid item aborts the entire batch, including otherwise valid earlier items. A batch containing only exact retries performs no new commit.

Historical verification groups actions by signing-checkpoint sequence and traverses at most one historical policy prefix per batch. Alternating old checkpoints therefore does not replay the complete history for each proposal. The common current-checkpoint path reuses the verified current state. An instrumented cold-cache test checks 120 actions across twelve checkpoints with 23 control applications, covering one current reconstruction and one historical prefix.

Single-action calls alternating uncached historical checkpoints can still require repeated prefix reconstruction. Bulk offline synchronization must use the batch API or an equivalently qualified ordered verifier. Neither API implements transport, resumable synchronization, or full-replica completion.

Current write guards allow 1,024 declared domains, 65,536 control records per domain, one million retained actions, 4 KiB of stored JSON per control, and 64 KiB per retained action. These are declared experimental write limits. Maintenance budgets are separate and configurable; default budgets must not be mistaken for structural proofs of all writer quotas. Large histories need capacity configuration and further qualification before production use. No history is silently deleted when a limit is reached.

## Integrity, backup, and recovery

Inspection checks every declared authority, canonical record, signed control chain, action identity and historical signature, and the ordering of signing and retention checkpoints. Controls or actions whose domain has no declared anchor, truncated control chains needed by a proposal, forged keys/signatures, and missing checkpoints fail inspection. Success establishes internal consistency relative to stored declarations; it does not independently trust those roots or prove the absence of unseen updates.

A temporary disk-backed checkpoint queue avoids cloning one complete policy snapshot per event or replaying controls for every historical action. Each control is applied once and each action signature is checked once during full journal inspection. Work counts, bytes, deadlines, and temporary-work requirements are bounded. Native model-tree verification and journal verification share aggregate maintenance budgets.

Backup profile 2 includes all three journal tables from the same pinned read view as objects, branches, and draft receipts. Restoration verifies the complete retained evidence in staging before publishing a new directory. Profile 1 byte encoding remains unchanged. See [backup encoding and recovery](BACKUP-AND-INTEGRITY.md).

Process-termination tests check before/after upgrade and around acknowledged control/proposal operations, then reopen and retrieve exact historical receipts. Synthetic capacity and flush failures must not produce successful durable acknowledgments for upgrade, registration, controls, individual retention, or batch retention. These are not physical power-loss tests or evidence of interruption at every internal storage instruction.

## CLI

First independently enroll the root using the [host trust workflow](HOST-TRUST.md). The account directory must be outside `project-repository`.

```sh
gitb enable-journal project-repository
gitb register-authority project-repository --trust-store account-trust --project <project-id> --domain <domain-id> --trusted-root <trusted-public-key>
gitb append-control project-repository --trust-store account-trust --project <project-id> --domain <domain-id> --trusted-root <trusted-public-key> \
  --expected-policy <predecessor> --record control.json
gitb retain-action project-repository --trust-store account-trust --project <project-id> --domain <domain-id> --trusted-root <trusted-public-key> --action action.json
gitb retain-actions project-repository --trust-store account-trust --project <project-id> --domain <domain-id> --trusted-root <trusted-public-key> --actions actions.json
gitb retained-action project-repository --domain <domain-id> --action <action-id>
```

Historically unverifiable or malformed proposals are rejected by these APIs; their input files are left unchanged. A separate bounded untrusted intake/quarantine and signed importer records remain required before the full offline-import workflow is complete.

Journal command inputs contain public evidence only. Separate credential commands use a protected software-key manager; private keys never belong in journal files. Native provider runtime qualification and an authenticated administrative UI remain required integration work. Existing [identity boundaries](IDENTITY-AND-ACTIONS.md), C-01/C-02, and D-01 through D-10 remain applicable.
