<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Atomic local realization of signed edits

The native Rust repository can apply an exact signed opaque-element edit and durably retain its content and attribution evidence in one transaction. This is a local implementation milestone. It does not establish shared admission, quorum confirmation, protected credential storage, or semantic BIM validation.

Ordinary `commit` calls still save explicitly unattributed drafts. Retaining a signed proposal in the [authority journal](AUTHORITY-JOURNAL.md) does not apply it. `realize_edit` is the separate operation that checks signed intent against actual content, policy, and branch state before changing the local model.

## Explicit profile upgrade

`Repository::enable_signed_realization` upgrades an existing authority journal to `gitb-signed-realization-v3`. The caller supplies a `BranchBinding` for every existing branch: portable name, stable `BranchId`, and declared authority domain. Names and IDs must be unique; domains must be registered. The upgrade creates five additional authoritative tables and changes the format marker atomically.

Existing revisions, model objects, request fingerprints, transaction receipts, controls, and signed envelopes retain their exact bytes and identities. Existing drafts remain unattributed and journal proposals remain proposals. Repeating the upgrade with the same complete bindings is safe; changing a binding fails. Older binaries reject the new format rather than ignoring its evidence. New code continues to read and restore profiles 1 and 2.

Profile 3 contains twelve tables:

| Table | Key | Value |
|---|---|---|
| `metadata` | Metadata name | Project ID and format marker |
| `objects` | Content ID | Existing canonical model blob, node, or revision |
| `branches` | Portable name | Empty head or revision ID |
| `transactions` | Transaction ID | Existing request fingerprint and revision ID |
| `authority_anchors` | Domain ID | Public root declaration |
| `authority_controls` | Domain ID and sequence | Original signed control record |
| `authority_actions` | Domain ID and action ID | Original signed action and first retention policy |
| `branch_identities` | Portable name | Stable branch ID and domain ID |
| `edit_descriptors` | Descriptor ID | Normalized canonical descriptor JSON |
| `edit_resources` | Typed resource content ID | Exact canonical resource bytes |
| `edit_realizations` | Domain ID and action ID | Immutable local realization record |
| `realization_transactions` | Transaction ID | Domain ID and action ID |

Open, verification, and backup require the exact inventory for each profile. Missing or unknown tables cause an error. The profile-3 journal remains usable; enabling the journal again validates the existing profile without downgrading it.

`create_branch_with_identity` atomically creates a new branch and binding. It rejects reused names, reused branch IDs, and unknown domains. The older untyped branch-creation API requires the explicit identity API on profile 3. These local bindings do not replace the protected branch/domain configuration required for future shared publication.

## Exact signed content and retained preimages

`SignedEditRequest` contains the original `SignedAction` and an [EditPackage](EDIT-PACKAGES.md). Only `Operation::Edit` is supported for local realization. Other operation kinds remain retainable as journal proposals; this API does not execute them as ordinary edits.

The package binds its project and stable branch, exact draft request, explicit reads, and complete declared resource set. Its derived `EditIntent` must equal the signed intent in full. The request hash commits the transaction ID, branch name, expected revision, message, write expectations, deletion markers, and exact replacement bytes. A valid signature over unrelated hashes cannot authorize a different request.

The native format stores normalized descriptors instead of embedding resource payloads in every historical record. Replacement bytes use the existing immutable model blobs. Typed blob/manifest resources occupy their own content-addressed table and are shared by unchanged content identity.

Three identities have different purposes:

- `signed_content` identifies the original signed envelope, including its confirmation and signature.
- `descriptor_id` hashes a distinct domain and normalized canonical descriptor JSON. The descriptor names replacement blobs and typed resources; it does not embed their payloads.
- `EditPackage::content_id` identifies the full canonical transport package, including its owned resource preimages. It is **not** the normalized descriptor ID.

The descriptor and retained leaves reconstruct the exact request, read commitment, resource commitment, and resulting signed intent. Inspection verifies every retained resource and declared typed dependency. Shared resource payloads are deduplicated, and full-history verification avoids hashing the same stored resource body for every descriptor.

Current input packages still own their resource bytes and include their complete declared graph. Disk deduplication does not imply a streaming upload protocol or a sparse package resolver. Neither package validation nor model realization can infer undeclared references inside arbitrary opaque element bytes. Qualified adapters must discover semantic dependencies.

## Preconditions and atomic order

The application supplies `RealizationContext`: an independently trusted project/domain/root anchor, optional independently remembered policy checkpoint, and expected local policy head.

Before first realization, the writer checks:

1. The original signature and attestation at the action's exact signing-policy checkpoint.
2. Eligibility under the actual expected policy head, using separate operation permissions.
3. The remembered checkpoint, when supplied, on the verified control chain.
4. Exact agreement between caller trust, action domain, signed branch ID, package branch ID, and stored branch-name/domain binding.
5. The entire current branch head against the request's expected head.
6. Every declared read against the actual base model, including read-only dependencies; writes must have matching read expectations.
7. Exact request, resource bytes, typed graph closure, and all declared profile limits.
8. Unique action/transaction identity and agreement with any previously retained original proposal.

The same immediate native transaction writes required blobs and resources, descriptor, original signed action if absent, deterministic revision, branch head, legacy transaction receipt, local realization record, and reverse transaction binding. A failed first realization leaves none of these new effects committed. It does not automatically retain a rejected proposal; the caller can use explicit journal retention separately.

Policy/ref comparisons and writes share one transaction, so a local revocation and a realization have a defined local order. Signing, user confirmation, payload acquisition, and network calls do not occur while holding the writer transaction. This local sequence is not a shared control-plane order.

The initial realization rule is strict whole-head compare-and-swap. Even disjoint edits require a matching base; a stale edit fails instead of being silently reapplied. C-02 remains open for future independent-edit admission and changed-base semantics.

An empty branch uses the existing project/branch-specific `empty_base` commitment when the request has no expected revision. This commitment does not create a revision or make a missing branch valid. A populated branch uses its actual revision ID.

## Identities, retries, and revocation

`ActionId` and `TransactionId` are independent identifiers. The action identifies immutable intent within its domain; the existing transaction ID remains project-scoped and is signed through the exact request commitment. Equal bytes are not required. Conflicting reuse of either identity is rejected.

An existing unattributed draft cannot be relabeled as an original signed realization, even with the same request. Later adoption requires a separate future event. A successful signed realization cannot receive an unattributed receipt through the draft API; callers retrieve its signed realization receipt instead.

An exact successful realization retry validates the original envelope, descriptor and resource preimages, reverse index, legacy receipt, historical policy eligibility, and deterministic model result. It returns the original revision and realized-policy head without moving a newer branch head backward. Later revocation can deny present eligibility while the original successful realization remains historical evidence.

The remembered checkpoint is enforced before a retry acknowledgment too. The expected policy head governs **first application**; retrieving an existing exact successful receipt does not create a new authorization decision or require the old expected policy to remain current. A proposal retained before revocation but never applied cannot enter this successful-retry path.

A realization receipt exposes:

- Original `signed_content`, `descriptor_id`, resulting revision, and first `realized_policy`.
- Separately evaluated `presented_policy` and `presented_policy_decision`.
- `durability: local-durable-realization`, `model_applied: true`, and `replayed`.
- `declared_content_closure_verified: true`, `semantic_dependencies_inferred: false`, and `shared_admission: false`.

For a retry, `model_applied` describes the verified original realization; `replayed` identifies that this call applied nothing again. The closure claim covers the declared opaque-edit package, not inferred BIM semantics or all payloads referenced by unrelated journal proposals.

The local realization record binds results but is not a signed quorum receipt or proof of physical execution time. Independently remembered checkpoints and known backup snapshots protect against known rollback; unseen revocations and fully compromised endpoints remain outside that guarantee.

## Fixed limits and trust boundaries

Signed opaque profile 1 uses fixed limits independently of mutable native draft settings: 10,000 changes, 1 MiB per replacement value, 16 MiB combined replacement and resource payload, and a 4,096-byte message. Read/resource counts, dependency edges, descriptor bytes, and canonical resource bytes have additional explicit bounds. Widening `Repository::set_limits` for a large unsigned draft import does not widen the signed profile. Lowering draft limits does not reinterpret previously valid signed history.

The realization CLI bounds its public input to 128 MiB before deserialization. Maintenance has separate model-object, resource, descriptor, authoritative aggregate, transition scratch-byte, pending-work, and deadline limits. The default 64 MiB generated-key-plus-canonical-byte allowance per realization-verification overlay is independent of the authoritative data quota and is not a total process-memory cap. These transport/work budgets do not imply production capacity qualification.

Every realization receives caller trust explicitly. Restored root declarations do not become trusted enrollment. Callers must establish and protect the project/domain/root anchor and any remembered checkpoint through their own trusted integration. The separate [credential lifecycle profile](CREDENTIAL-LIFECYCLE.md) adds retained public ceremonies, permanent project reservations and protected software-provider integration. Enrollment/recovery UI, native-provider qualification and an organization authority service remain unfinished.

Profile 3 enforces credential/subject binding per authority domain. The explicit [credential lifecycle profile](CREDENTIAL-LIFECYCLE.md) extends this with permanent project-wide root/subject/device reservations and rejects conflicting retained histories. Organization-wide federation and protected host trust remain AUT integration work. Domain signatures alone do not establish those properties.

## Verification and independent recovery

[Integrity inspection and backup](BACKUP-AND-INTEGRITY.md) cover all twelve profile-3 tables from a pinned read view. Verification checks stable bindings, normalized descriptor identities, typed resource hashes and dependencies, exact signed intent, actual base reads, deterministic result transitions, reverse indexes, legacy receipts, and historical realized-policy eligibility.

Backup profile 3 retains descriptor/resource preimages and evidence outside current heads. Restore verifies the complete implemented profile in staging before publishing a new directory. Removing an object or resource from the current model does not erase its retained history. A valid checksum does not authenticate a root, prove freshness, or replace the optional independently known snapshot.

These checks establish the declared local opaque-edit closure. They do not fetch arbitrary content named only by a journal action hash, validate geometry, implement shared synchronization, or certify a complete collaborative replica at a remote checkpoint.

The native writer, verifier, integration, and CLI tests cover successful atomic edits, extra read preconditions, deduplication, identity conflicts, competing conditional writers, revocation-aware retries, known checkpoint loss, corrupted links, coherent forged results, and independent staged recovery. See [implementation evidence](IMPLEMENTATION.md) for executed checks and their platform boundaries.

## CLI

After independent [host root enrollment](HOST-TRUST.md), journal setup and authorized credential controls:

```sh
gitb enable-signed-realization project-repository --project <project-id> --bindings branches.json
gitb branch-with-identity project-repository --project <project-id> --binding new-branch.json
gitb realize-edit project-repository --project <project-id> --domain <domain-id> \
  --trust-store account-trust --trusted-root <trusted-public-key> --remembered-policy <known-policy-head> \
  --expected-policy <current-local-policy-head> --edit signed-edit.json
```

The CLI consumes public signed evidence; it does not generate, unlock, or persist private keys. Ordinary draft preservation remains available without manufacturing authenticated authorship.

Shared control authority, native credential qualification, account trust migration and broader audit/model checkpoints beyond the implemented local policy floor, untrusted intake, importer provenance, typed adapters, semantic merging, live networking, consensus, delivery/review workflows, browser persistence, and production qualification remain in the [implementation sequence](IMPLEMENTATION.md) and [open contracts](OPEN-QUESTIONS.md).
