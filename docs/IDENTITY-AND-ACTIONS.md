<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Experimental identity and signed-action foundation

This portable Rust layer verifies public signatures, credential attestations, historical permissions, and exact signed intent. Native `commit` operations remain unattributed drafts; inspecting an action does not publish it or attach it to a stored revision. The [native journal](AUTHORITY-JOURNAL.md) retains public control chains and signed proposal evidence independently of model application. The separate [signed local realization](SIGNED-REALIZATION.md) workflow atomically applies exact signed opaque edits and retains their evidence.

## Trust and attribution

The application explicitly supplies a `TrustAnchor`: project ID, authority domain ID, and trusted root public key. Imported evidence cannot select or replace this anchor. Trust in the initial root must be established through an authenticated administrative procedure outside this experimental layer.

A signed, sequenced control chain enrolls credentials, changes permissions, and revokes credentials. Each record binds its project, domain, predecessor, sequence, issuer, and complete change. Only the pinned root or an active enrolled user administrator can issue controls. Applying a failed record leaves the state unchanged. All controls require explicit confirmation of the exact canonical body digest; the confirmation is signed and checked when importing records.

Within one authority domain, credentials bind a public key permanently to one typed subject: user, node, or service. Within that domain, a key cannot be reassigned, reused after revocation, or enrolled as both the root and an action credential. The explicit [credential lifecycle profile](CREDENTIAL-LIFECYCLE.md) additionally enforces permanent project-wide subject/device/root-role reservations across domains; organization-wide federation remains pending. Multiple separately enrolled keys may belong to one user. Machine keys cannot authorize human edits or approvals. Node permissions are limited to computation and connection; services cannot receive approval, delivery, or administrative permissions in this profile. Explicit delegation profiles remain future work.

The binding proves that the trusted control authority attested a subject identifier. It does not establish a person's civil identity, physical presence, or freedom from credential theft. Names, email addresses, operating-system accounts, and network addresses are not identity proofs.

## Signatures and providers

The experimental cryptographic profile uses Ed25519 with strict verification from `ed25519-dalek` 2.2.0. Public keys must have canonical compressed encodings and must not be weak keys. Public keys and signatures use exact lowercase hexadecimal JSON encodings. Credential IDs hash a domain separator and the public key, rather than an email or machine name. [Provider documentation](https://docs.rs/ed25519-dalek/2.2.0/ed25519_dalek/) describes the primitive; protocol encoding is defined by this implementation and its fixed vectors.

`Signer` is the platform-provider boundary. Signing helpers validate provider output before success. `MemorySigner` is for embedding and testing; it is not protected credential storage. It does not generate seeds, persist keys, prevent process dumps, or erase caller-owned seed copies. The underlying key zeroizes its owned secret when dropped. Production key enrollment needs qualified randomness and platform or hardware credential providers. The separate `bimv-credentials` crate supplies experimental sealed software-key storage adapters with explicit native runtime limitations; see [credential lifecycle](CREDENTIAL-LIFECYCLE.md).

`SigningSession` takes caller-supplied monotonic durations, avoiding a native clock dependency. It drops its provider on explicit lock, an idle deadline, or clock rollback. Signing checks the deadline; a host requiring idle lock without a signing attempt must call `expire_at` from its lifecycle/timer integration. This wrapper cannot invalidate key copies held elsewhere or guarantee that an external device forgets a key.

## Immutable actions

An action binds version, canonical profile, project, authority domain, logical action ID, typed actor, credential, claimed node/session, signing-policy checkpoint, optional claimed timestamp, ordered provenance, and a typed operation. Operation-specific fields bind revision, changeset, resources, branches, jobs, and validation roots as appropriate. Canonical binary encoding uses domain separators, fixed-width big-endian values, explicit tags, and bounded ordered lists. JSON is a transport view and is never the signature preimage.

Merge, rebase, approval, delivery, and publication require confirmation of the exact action-body digest. Routine signing cannot silently perform them. Confirmation itself is covered by the signature. This enforces an API intent boundary; it is not proof of a secure display or a human clicking a button.

Approvals bind both branch IDs, both revision IDs, merge base, exact candidate revision, validation profile, and validation results root. Changing any of these invalidates reuse of that approval context. Rebase creates a new action with nonempty references to original signed-envelope content hashes. It does not rewrite or impersonate the original signer. Referenced source retention and dependency closure require the future repository admission layer.

Historical verification uses the exact retained policy checkpoint. Eligibility at a later presented policy additionally requires the same anchor and an extending control history, active credential, same subject, and sufficient permission. An old claimed timestamp cannot bypass a received revocation. A revoked action can remain valid historical evidence while being ineligible for new integration. Verification reports are diagnostic data, not transferable authorization capabilities.

Signed node and session fields record origin claims. Authenticating the actual transport endpoint requires the future authenticated channel. Valid signatures alone do not deduplicate logical action IDs, enforce branch preconditions, verify resource closure, execute model validation, admit a transaction, or establish quorum order. The native `realize_edit` integration supplies action/transaction uniqueness, actual read and branch preconditions, declared resource-graph verification, and atomic local opaque-model application. Its [local realization guarantees](SIGNED-REALIZATION.md) do not establish semantic validity, shared admission, merge behavior, or quorum order.

## Public evidence inspection

`AuthorityDossier` contains a profile, retained control records, and one signed action. It contains no private keys and deliberately carries no automatically trusted root. The library reconstructs policy from verified records. The CLI limits its input to 16 MiB; control history is bounded to 65,536 records, permission lists to eleven entries, and action provenance to 256 unique ascending content hashes. Direct library callers must also bound their transport input before deserialization.

```sh
bimv inspect-action evidence.json \
  --project <project-id> --domain <domain-id> \
  --trust-store account-trust --trusted-root <trusted-public-key> \
  --remembered-policy <previously-authenticated-policy-head>
```

The independent [host trust store](HOST-TRUST.md) must already pin this root. Its saved policy floor is always enforced and advanced from verified evidence. The optional remembered checkpoint is an additional constraint that must occur in the same verified chain; newer extensions are allowed. This rejects truncation behind a checkpoint the host already knows. Without received evidence of a later revocation, an offline verifier cannot discover it. Even a remembered checkpoint does not establish global freshness.

Output separately reports historical attribution and eligibility under the presented control head. A valid historical action with a later revocation produces a successful inspection with a `denied` policy decision. A malformed chain, invalid signature, substituted trust root, or missing remembered checkpoint fails inspection. A valid newer control chain is remembered before action evaluation, so an invalid action cannot suppress an otherwise verified received revocation. Output explicitly states `freshness_scope: presented-policy-only` and `shared_admission: false`.

This command replays the supplied control history for each inspection. It is bounded diagnostic tooling, not the future high-throughput synchronization path. The [native journal](AUTHORITY-JOURNAL.md) provides bounded proposal batches, verified control-state caching, remembered-checkpoint guards, and conflicting action-ID rejection. Shared admission still requires shared ordering and signed admission/audit anchors beyond the independently persisted local policy floor. Policy forks can be detected when known histories are compared; this layer cannot choose an authoritative fork without consensus or recovery rules.

## Qualification still required

The portable test suite covers known signature vectors, strict encoding, signature malleability, faulty providers, wrong keys and contexts, role separation, atomic rejected controls, revocation, historical evidence, control ancestry, checkpoint truncation, exact approval binding, provenance bounds, and signing-session lifecycle. These checks do not complete the authentication acceptance scenarios.

Remaining work includes native provider runtime qualification and enrollment/recovery UX, account migration and broader signed audit/checkpoint persistence beyond the implemented [host root/policy store](HOST-TRUST.md), root rotation, administrative recovery, authenticated shared admission and revocation ordering, shared signed audit and admission anchors beyond the implemented local journal/realization history and backups, remote event replay indexes, dependency closure outside declared opaque-edit graphs, transport identity, host multi-device/account integration, and platform/security qualification. Public separate-device endorsement and atomic key replacement are implemented in the [credential lifecycle](CREDENTIAL-LIFECYCLE.md), independently of native provider qualification. The experimental encodings are not a stable public collaboration protocol.
