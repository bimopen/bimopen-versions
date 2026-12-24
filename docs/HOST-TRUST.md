<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Independent host roots and remembered policy

BIMopen Versions separates a project's public authority declarations from the host's decision to trust them. The experimental `bimv-trust` crate stores explicitly confirmed roots and the minimum verified policy checkpoint already known to that host. Authenticated CLI inspection, administration, proposal retention, signed realization and credential signing require this independent store. A copied or restored model repository cannot select its own trusted root or erase a remembered revocation.

This store protects **root and policy history**. Model/history floors are implemented separately; the prepared-storage recovery coordinator consults this store before publishing a proposed model replica. Neither layer establishes a shared latest head, a shared signed-audit floor, quorum admission, endpoint identity, or unseen revocation detection. Core `Repository` APIs remain low-level interfaces whose callers supply and protect their trust context; using them directly does not implicitly use this host store.

## Explicit enrollment

Choose an account-local directory outside the model repository. The CLI requires an explicit `--trust-store`; there is no automatic default, missing-store creation, or weaker fallback for authenticated commands. The example directories below are separate siblings.

```sh
bimv trust init --trust-store account-trust
bimv trust prepare-pin --trust-store account-trust \
  --project <project-id> --domain <domain-id> --trusted-root <root-public-key>
```

`prepare-pin` displays the complete public context, a domain-separated root fingerprint and the exact confirmation digest. It does not open the store or establish trust. Obtain and compare the root fingerprint through an independently trusted administrative channel. A fingerprint copied from the same untrusted project or message supplies no independent verification.

```sh
bimv trust pin-root --trust-store account-trust \
  --project <project-id> --domain <domain-id> --trusted-root <root-public-key> \
  --fingerprint <independently-verified-fingerprint> --confirm <exact-context-digest>
bimv trust status --trust-store account-trust
```

The confirmation binds the project, domain and exact root key. It records the caller's assertion of independent verification; matching bytes cannot prove a person's identity, physical presence or a secure display. Enrollment starts at that anchor's sequence-zero policy checkpoint. Repeating enrollment for the same root preserves its existing floor. A different root for the same project/domain is rejected; root replacement and rotation are not implemented by this command.

Stored pins are public account state, not private signing keys. No trust command creates, unlocks or deletes an OS-vault entry. Protected credential signing remains a separate explicit operation.

## Automatic floors

Single-domain authenticated commands require the store and independently expected project/domain/root. Prepared-storage recovery instead checks every candidate declaration against its independently saved pin and binds the project through exact recovery confirmation. `--trusted-root` cross-checks the saved pin; it cannot override it. Optional `--remembered-policy` adds another checkpoint that must occur in the same verified chain. It never replaces or lowers the stored floor, and unrelated checkpoint hashes are never compared numerically to choose a winner.

```sh
bimv inspect-action evidence.json --trust-store account-trust \
  --project <project-id> --domain <domain-id> --trusted-root <root-public-key>
bimv retain-action project-repository --trust-store account-trust \
  --project <project-id> --domain <domain-id> --trusted-root <root-public-key> \
  --action action.json
```

A valid extending policy is durably remembered before trusted success. Older or competing chains fail even when the caller omits `--remembered-policy`. Inspection verifies and remembers the control chain independently of action validity: a valid received revocation is not forgotten because the accompanying action has a bad signature or cannot be admitted. A malformed control chain cannot advance the floor. A valid newer policy can also be remembered when an administrative request is subsequently rejected; invalid requested controls cannot hide an already verified received revocation.

Unattributed draft saving and explicitly unverified public inspection remain usable without authentication. Failure of an authenticated operation does not automatically switch it to that mode. `retained-action`, raw credential artifact inspection and full repository integrity inspection remain diagnostic evidence operations, with their documented trust limitations.

For signing and public enrollment preparation, the CLI checks the saved floor and current repository policy before provider access. It releases account-store ownership before a provider operation, then reopens and verifies policy again before publishing the public artifact. A newer known floor or changed expected policy blocks stale export. A signature might already have been computed when that final check fails; no private-provider cancellation or human-presence guarantee is implied.

## Offline checkpoint evidence

`CheckpointAdvanceProof` transports a bounded canonical full signed policy prefix. A host or library integration can export this public evidence independently of model data. The receiving host must already have independently confirmed the root.

```sh
bimv trust observe-checkpoint --trust-store account-trust \
  --project <project-id> --domain <domain-id> --trusted-root <root-public-key> \
  --proof checkpoint-proof.json
```

The command verifies the exact current saved predecessor and the signed prefix before advancing. A stale proof whose predecessor is no longer current is rejected; it does not reset the floor. Same-root forks are rejected. This transport neither enrolls a supplied root nor proves that no newer policy exists elsewhere. A new account or machine needs its own independent root decision and appropriately verified policy evidence.

## Repository writes and interrupted operations

A short exclusive account-store guard serializes local floor changes. Proposal retention and signed realization hold this guard across policy observation, the local repository writer and final policy observation. Their native writers enforce the saved floor. This prevents another local process from advancing the account floor between the admission check and model application. No guard is held across a native provider prompt or network operation. Contention fails with a busy error; this implementation uses global store ownership rather than a qualified concurrent account service.

Policy-changing operations affect two independent durable stores. Before authority registration, a control append or proof-mode activation changes the repository, the coordinator durably records a pending operation in the account store. It retains exact bounded public inputs, operation identity and projected policy targets. Multi-domain activation stages one project barrier for the complete operation. Staging reserves completion-receipt capacity before the repository mutation.

A pending barrier blocks other authenticated work for that project, including inspection, signing and new checkpoint observation. Status remains available. Normal commands may retry the exact retained operation; explicit recovery uses its displayed operation ID:

```sh
bimv trust status --trust-store account-trust
bimv trust recover project-repository --trust-store account-trust \
  --operation <pending-operation-id>
```

Recovery retries only the retained operation and verifies the actual resulting policy before finalizing the floor. It cannot force-clear a barrier, substitute inputs or guess that an older repository means the original write never committed. Restore the necessary retained repository history or provide an extending verified repository when recovery needs it. Recovery also remembers a valid competing policy, including a received revocation, while preserving the unresolved barrier. A later older repository cannot erase that knowledge or make the pending conflicting operation admissible. Choosing between conflicting policy histories requires an explicit future recovery procedure; no branch is guessed, silently selected or reset.

Success is acknowledged after repository processing and durable trust finalization. On failure, the coordinator exposes `coordination.repository_write` as `not_attempted`, `returned_success` or `uncertain`, preserving the operation ID and any original public result in `coordination.retained_result`. A finalization error after a successful repository call must not be interpreted as an unapplied or rolled-back change. Keep the pending intent and use exact recovery. The two stores are not one filesystem transaction.

## Prepared model-storage recovery

A model with an unresolved prepared storage witness cannot be opened normally, so ordinary `trust recover` cannot repair that original container. First inspect its exact retained candidates without mutably opening it:

```sh
bimv storage inspect-pending quarantined-repository
bimv storage recover-pending quarantined-repository new-repository \
  --trust-store account-trust --confirm <displayed-confirmation>
```

The account store must already exist and remain outside both model containers. This requirement also applies to pure unsigned local drafts; there is no implicit empty-store fallback. A new host must explicitly establish its trust context rather than adopt project-supplied roots or discard saved floors. Preparation reconstructs and verifies prior/proposed snapshots through write-denying handles. Publication chooses only the exactly confirmed proposal into a new physical replica. The original stays quarantined and unchanged.

The coordinator requires every declared root to match its independent pin and preserves every known nonzero project-domain floor. An omitted known domain, incompatible policy or mismatched pending operation blocks publication. It nevertheless examines other candidate domains and retains compatible extending policy evidence before reporting refusal. An already known revocation cannot be replaced by a stale proposal.

When a project has a host pending intent, its original exact records and target checkpoints must already be retained in the proposed candidate. No missing control, registration or activation is applied during this recovery. The coordinator learns and validates policy in an initial account-guard pass, releases ownership while privately staging the complete destination, then reacquires a guard to recheck the latest source/policy context, publish the new replica and finalize that same pending ID. There is no force-clear or automatic policy-fork selection. The receipt's `independent_policy_verified` flag concerns pinned roots and known floors, not fresh human authentication or shared admission.

If the new replica was published but host finalization failed, keep the structured `returned_success` result and original operation ID, then continue through the healthy new replica:

```sh
bimv trust recover new-repository --trust-store account-trust \
  --operation <original-pending-operation-id>
```

Do not overwrite an existing destination or infer rollback from an `uncertain` error. Inspect it and preserve both the source evidence and host barrier. General administrative reconciliation of incompatible histories, account disaster recovery and platform/power-loss qualification remain open. See [model/history durability](MODEL-HISTORY-DURABILITY.md) for classification, source fingerprints, budgets and temporary-directory requirements.

## Account storage and durability boundary

The dedicated directory contains the versioned trust database and a protected redo witness. Unix checks require owner-only store directory/file permissions, the expected account owner, a single-link regular database file and safe ancestors. Protected OS ancestor aliases are resolved in filesystem order: each original and expanded target directory must resist replacement by another account, and every link must belong to the current account or root. Resolution is bounded to forty links and 256 expanded components, preserves parent-component semantics and still rejects a final store-directory alias, including one followed by a trailing current-directory component. The CLI validates the supplied location before comparing its canonical location with the model repository.

Windows uses an owner-only protected ACL and checks replacement rights and reparse points. New database and witness temporary files explicitly receive current-user ownership; a process token can otherwise supply a group as the new object's default owner. Existing files remain validation-only. The descriptor comparison permits the documented automatic-inheritance metadata bit on an otherwise identical protected owner-only ACL; it still rejects broader or unprotected access and entries marked as inherited. See the primary [new-object ownership](https://learn.microsoft.com/en-us/windows/win32/secauthz/owner-of-a-new-object) and [descriptor-control](https://learn.microsoft.com/en-us/windows/win32/secauthz/security-descriptor-control) documentation. Unsupported protection fails closed; there is no plaintext or permissive-location fallback.

The experimental account profile allows 65,536 pins, 1,024 domains per policy operation and 100,000 completion receipts, including capacity reserved for pending operations. Exact public operation input is limited to 4 MiB; existing policy history remains bounded to 65,536 controls per domain. These limits do not prune history or establish deployment capacity.

The database stores bounded pins, pending intents and immutable completion receipts. The bounded `head-witness.json` redo witness binds a random public store identity and exact typed preimages/postimages. It is synchronized before an immediate, two-phase database transition. Reopening verifies matching postimages or conservatively replays an exact preimage-matched transition. Conservative replay changes only host trust state; it does not automatically execute a model operation. On Windows, atomic witness replacement uses a write-through filesystem operation. An uncertain commit poisons that guard; a new guard must reconcile the witness. Missing, conflicting or malformed state fails closed instead of recreating a fresh database or silently accepting an older valid database header. These are local durability checks, not physical power-loss qualification.

Keep account trust state separate from project backups and peer transfer. Restoring a project backup alone must not restore an older account floor. Do not treat a copied trust database as an independently verified account enrollment. Account-state backup and migration need a trusted, quiescent host procedure preserving all store files; the CLI does not implement a general account-backup or disaster-recovery workflow.

These protections assume a trusted host/account and supported local filesystem semantics. They cannot detect an attacker or administrator replacing the complete account store and witness with an older matching copy, compromising the process, or choosing an entirely different trust-store location. Account takeover, remote revocation discovery, secure administrative UI, root rotation, shared policy ordering, full signed-audit anchoring and platform deployment qualification remain separate work. See [implementation status](IMPLEMENTATION.md) and [open contracts](OPEN-QUESTIONS.md).
