<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Credential lifecycle and protected software signing

Status: experimental implementation. This adds retained public enrollment evidence, permanent project-wide key reservations, signed proof-mode activation, and a separate native software-key provider. It does not complete authenticated collaboration, shared admission, root disaster recovery, or platform qualification.

## Trust and attribution

A caller supplies the independently trusted project, domain, root public key, and any remembered policy checkpoint. A root copied from a project is a declaration, not independent trust. `Repository::authority_policy_snapshot` returns a verified, pinned public policy snapshot after checking these inputs; the reader and cache lock are released before returning. Hosts can validate public intent before showing a credential prompt without holding a database writer.

Signed records identify an exact public key, subject and logical device under the presented authority policy. They do not prove a legal identity, human presence, exclusive physical-device possession, or knowledge of updates that the machine has never received. User, node, service and authority-root roles remain distinct. A logical `NodeId` is not hardware attestation.

## Public ceremonies

Every challenge binds the project, domain, pinned anchor identity, exact current policy, nonzero enrollment ID, subject, new public key, logical device, ordered permissions, purpose and issuing administrator. The root or an active user administrator signs the exact challenge with a content-bound confirmation. The new key proves possession over a different signature domain. The final signed control commits the entire ceremony and advances the policy once.

| Purpose | Required evidence | Result |
|---|---|---|
| First enrollment | Authorized challenge and new-key possession | Introduces a previously unseen subject and a new key/device binding. |
| Additional device | Above, plus endorsement from an active credential of the same user | Adds a different previously unused logical device; retains the existing active key. |
| Rotation | Authorized challenge, new-key possession and old-key endorsement | Replaces an active key for the same subject and its known device atomically. |
| Recovery | Authorized challenge and new-key possession; no lost-key endorsement | Replaces an active or already revoked credential for the same subject. Existing revocation history stays intact. |

Additional-device enrollment is a public-artifact workflow:

```text
Administrator                    New device                    Existing device
     |                                |                                |
     |-- signed public challenge ---->|                                |
     |                                |-- public possession proof ---->|
     |                                |                                | verify authority,
     |                                |                                | policy and new proof
     |<-------------------------- endorsed public ceremony ------------|
     | verify complete ceremony       |                                |
     | sign final policy control      |                                |
     +-------------------- retained public history --------------------+
```

The old key need not be copied to the new machine. `EnrollmentProof` is the transferable partial proof; `endorse` validates the challenge, context, subject and possession proof before invoking the old signer. `into_ceremony` only completes purposes that require no old-key endorsement. Partial proofs are not enrollment or model authorization. Both machines need the same exact public policy context; a changed policy requires a newly prepared challenge rather than silently rebinding the old proof.

Keys cannot be reassigned within a domain. Permanent project reservations also prevent another domain from assigning a retained key to a different subject, device or authority role, even after revocation. Reusing the identical subject/device binding in another domain is permitted; revocation remains domain-specific. An authority-root key cannot also be a subject key in the project. Organization-wide identity federation and root-key replacement remain future work.

Enrollment IDs are retained as domain-scoped consumed challenges. Exact retries retrieve the original control identity and check its retained reservation/receipt; changed reuse is rejected. Challenges use exact policy binding rather than an untrusted wall clock for freshness. Losing an unpersisted newest checkpoint still leaves a rollback boundary; protected host checkpoint persistence is not implemented by the repository.

## Explicit native profile 4

The marker is `bimv-credential-lifecycle-v4`. It preserves all twelve profile-3 tables and adds:

| Table | Key | Value |
|---|---|---|
| `project_credentials` | 32-byte credential ID | Canonical public JSON containing the exact public key and permanent AuthorityRoot or Subject/device binding; at most 512 bytes. |
| `enrollment_challenges` | 16-byte domain plus 16-byte enrollment ID | 32-byte ID of the retained successful lifecycle control. |

Upgrade requires one exactly confirmed, validly signed `RequireCredentialProofs` activation extending the actual current policy of every registered domain. The upgrade verifies retained old histories, reserves all roots and subject keys including revoked bindings, appends the signed activations, creates both indexes, and changes the format in one immediate transaction. Conflicting old histories abort the upgrade without choosing an owner or rewriting signatures. A project with no domains can upgrade with an empty activation set; future domain registration then requires its own signed activation.

New domains use `register_lifecycle_authority(anchor, activation)` with an exact first activation; existing-root registration cannot replace a root. The signed activation is a permanent policy transition: replay forbids subsequent legacy `Enroll` records. An unsigned format marker or index alone cannot authorize bypassing the boundary. Earlier legacy controls keep their exact version-1 canonical bytes and IDs. New activation/lifecycle controls use distinct version-2 canonical/signing/identity domains, with a 1,536-byte canonical body limit; stored signed-control JSON remains capped to 4 KiB. Older profile parsers reject these controls and older binaries reject the new repository marker.

Historical legacy credentials keep `device: None`. They do not acquire device evidence retrospectively. New profile-4 model realizations require an exact enrolled logical device; explicit recovery/rotation to a fresh key supplies the new attestation. Successful pre-activation receipts remain retryable without moving newer heads, even after replacement or revocation. First-realization eligibility is checked at its retained historical policy checkpoint, including the signed activation rule, during both exact receipt retrieval and complete restore verification. Retaining a valid historical proposal remains distinct from applying it.

A persistence error does not acknowledge a durable operation but can leave an uncertain committed outcome. Reopen and inspect retained evidence, then retry the exact signed record and challenge identity; do not silently generate a replacement key or challenge to hide that uncertainty.

Current bounds remain 1,024 authority domains, 65,536 controls per domain and one million retained actions. The project reservation ceiling is 1,024 times 65,537; it is a checked structural bound, not a measured capacity claim. Lifecycle evidence consumes retained control capacity. Bounds fail explicitly; history is never silently discarded.

Full verification rebuilds expected public reservations and challenge receipts from signed histories in disk-backed scratch tables and compares every stored row, including orphan rows. It checks that every profile-4 domain has a signed activation. The existing authority pass verifies each control once; no policy clone per enrollment or per stored action is required. Scratch cache, policy snapshots and provider allocations retain their separately documented bounds. Profile-4 backups include all fourteen authoritative tables from one pinned view; see [backup encoding](BACKUP-AND-INTEGRITY.md).

## Protected software keys

The separate [`bimv-credentials`](../crates/bimv-credentials/README.md) crate implements a bounded manager with injected providers and explicit desktop adapters:

- Linux: persistent Secret Service with encrypted transport.
- Windows: local Credential Manager persistence, without selecting the upstream roaming default.
- macOS: local non-synchronizing desktop Keychain storage.

These store an Ed25519 software seed. Unlocking brings the seed into a managed process signer; nonextractable hardware signing and mandatory biometric or physical-presence enforcement are not claimed. Other platforms return explicit unavailability for native storage while portable public verification remains usable. No plaintext fallback is provided.

A sealed record binds project, exact AuthorityRoot or Subject owner, logical node, public key, credential identity and seed. Unlock derives and compares the expected key. Creation uses a random 256-bit slot in a fixed application namespace, checks absence, writes, and verifies readback. Selected native stores provide upsert; this is not cross-process atomic create-if-absent. Trusted account-local public handles must never be imported automatically from a project or network message.

Hosts must persist the prepared public handle before requesting an external store write, then drop the preparation to wipe its retained seed. A failed acknowledgment can leave an entry present; preserve its locator and inspect the uncertain outcome rather than creating or deleting keys silently. Enrollment is a separate public operation, so a locally created key is not already authorized.

Manager-bound one-use unlock tickets, generation invalidation, explicit lock, cancellation and handle limits prevent late responses from installing keys after a lock or account switch. A host must run blocking native operations on an appropriate worker, wire suspend/screen-lock/account-switch events, and use signing-session idle expiry. Cancellation need not dismiss an operating-system prompt. At most 64 unlock requests and 64 unlocked handles are retained. Owned seed/record buffers are zeroized and diagnostics redact secrets; provider memory, compiler copies, swap and process dumps remain outside that guarantee.

Tests use isolated fake stores for roundtrips, malformed records, mismatched scopes, entropy/store errors, uncertain writes, readback failures, cancellation, late completion, lock/drop and delete/unlock races. Native connection initialization is read-only availability evidence. The opt-in disposable native-entry test is separate and requires explicit store-mutation permission plus a trusted recovery-locator file. One explicitly authorized local Linux run passed creation, readback, reopen through a new backend instance, unlock, Ed25519 sign/verify, lock rejection, deletion and confirmed entry absence. The public recovery locator was persisted before the first entry operation. This is one local runtime result; no reboot-persistence, other-OS runtime or deployment qualification is inferred from it. Fake-store and cross-compilation results remain separate evidence.

## Remaining work

Independent [host root/policy persistence](HOST-TRUST.md) is implemented separately from this repository profile. User-facing account administration and migration, root rotation and prearranged disaster recovery, organization-wide identities, malicious intake/import provenance, authenticated encrypted transport, shared admission, platform lifecycle integration and real native-provider qualification remain required. Copying or restoring a repository supplies public evidence, never a signing key or independent trust decision. Existing unsigned drafts remain usable and unattributed when credentials are unavailable.


## Command-line workflow

`bimv credentials --help` lists explicit public inspection, preparation and signing operations. No private seed is accepted through arguments, environment variables or JSON. Every signing command requires an independently enrolled `--trust-store` and the expected `--project`, `--domain`, `--trusted-root`, `--expected-policy`, local `--node`, account-local `--handle`, exact `--confirm` digest and a new output file. The saved policy floor is automatic; `--remembered-policy` adds another known-history constraint. Failed public-context checks run before native-store initialization/unlock; actual mutation still rechecks the database transaction.

`credentials create --scope scope.json --handle local-handle.json` creates a pending local software key. Scope contains `project`, `owner` and logical `node`; owner distinguishes `AuthorityRoot` from a typed `Subject`. The command publishes a synced account-local public handle before requesting the store write. Keep the handle in trusted account-local configuration outside versioned project data, even if creation reports an uncertain outcome. `credentials inspect local-handle.json` reads public metadata without accessing the store. Creation itself does not authorize a key. `credentials probe` initializes only the selected provider connection and reports capabilities; it touches no secret entry.

For an existing authority, prepare a control from a public `ControlChange`, inspect its exact digest, sign it and separately append the resulting public record. Signed proof activation is prepared this way before `enable-credential-lifecycle ... --trust-store account-trust --activations activations.json`, whose input is an array containing one signed activation per current domain. `register-lifecycle-authority ... --trust-store account-trust --activation activation.json` registers a new domain. The preparation/signing commands' `--new-authority` mode is limited to a valid first proof-mode activation; it cannot replace an existing root.

For enrollment, an administrator uses `prepare-challenge` with a public intent (`subject`, `public_key`, `device`, ordered `permissions`, `purpose`) and `sign-challenge` with the reviewed challenge digest. On the new device, `prove-enrollment` verifies the signed authority context and uses only the new key. For device linking or rotation, transfer that public proof to the old device, inspect it with `inspect-proof`, and invoke `endorse-enrollment` with the displayed endorsement digest. First enrollment and recovery use `complete-enrollment` without an old key. The administrator embeds the complete public ceremony in a `CredentialLifecycle` control, prepares/signs it, then separately appends it. Incomplete proofs cannot be retained as completed enrollment controls.

`sign-action` signs reviewed intent using a matching enrolled subject handle; authority-root handles cannot sign model actions. Signing produces a public artifact and does not retain it or change a model. Proposal retention and `realize-edit` remain separate commands with their own eligibility and transaction checks. A standalone signing invocation obtains a verified repository policy snapshot and independently enforces the saved floor. It rechecks repository policy and account trust before provider access and again under a short guard through public artifact publication. No account-store guard or repository transaction is held across the provider call. These bounded checks may reconstruct policy more than once per invocation; a newly learned revocation or changed expected head blocks stale export. Persistent host integrations can reuse validated state and signing sessions with the required checkpoint guards. No high-throughput CLI or long-control-history timing is measured here. Output artifacts never overwrite existing files; public credential inputs and outputs are bounded to 128 KiB. Public inspection displays commitments without asserting independent root trust or completed enrollment.
