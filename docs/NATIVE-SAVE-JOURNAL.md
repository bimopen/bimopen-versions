# Native local-save journal

SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
SPDX-License-Identifier: AGPL-3.0-or-later

Status: experimental implementation with local qualification. This experimental adapter-owned path connects an exact prepared native delta to a durable local intent and an atomic model/outcome write. It is a local storage component, not a complete editor integration or shared collaboration protocol.

## Durable sequence

```text
Original native batch + fully validated immutable native baseline
                         |
                         v
             Private prepared native operation
                         |
              exact canonical batch binding
                         v
            Bounded private journal preparation
                         |
               durable intent admission
                         v
            Immutable intent in explicit journal lane
                         |
                         v
       +---------- one protected transaction ----------+
       | exact native model write                     |
       | exact journal outcome containing model CID   |
       +----------------------------------------------+
                         | durable fresh ACK
                         v
       Infallible native cursor + staged index adoption
```

The caller explicitly creates an empty journal branch before preparing a single-use lane. The model and journal branches differ, and intent, model and completion transactions are pairwise distinct. Preparation and verification never create missing branches. One lane represents one save operation in this initial implementation; pending-queue discovery, reusable lane scheduling and journal authority need separate work. Branch naming does not reserve ownership.

`prepare_journal` accepts an existing opaque prepared native or indexed batch, the complete original `NativeBatch`, a `JournalPlan` and explicit `JournalLimits`. It checks every original request field and projected change against the actual private prepared operation. The bounded canonical intent retains the raw namespace and key, preimage, replacement presence and exact bytes, including deletions, empty values, unknown metadata and opaque payloads. Supplying a public batch or receipt cannot create private native validation evidence. Unsupported native/projection/journal profiles are refused rather than silently converted.

`retained_journal_intent(&prepared, &journal)` verifies a previously retained stage without publishing a missing intent. Reconstruct the exact original private native preparation and journal template first. The lookup checks the full captured capability in the same pinned receipt read, verifies the actual stage transition and finishes with health/format checks on both hit and miss. It does not require matching current model/journal heads or the original cached cursor. `Some` returns an opaque `VerifiedJournalIntent` with one fixed shared pending reservation; dropping it releases that reservation. A miss or error releases provisional ownership. An already full pending allowance may therefore refuse even a lookup miss.

Observed stage absence reserves no transaction and cannot authorize cancellation or editor consumption. Public decoded records and public receipts remain diagnostic data. The indexed counterpart retains clean/index-cursor guards while leaving its possibly consumed patch untouched. This explicit originally re-prepared lookup is separate from automatic pending/completed discovery, higher-level recovery-session construction and deleted-branch cold recovery.

`admit_journal` first uses the read-only lookup; only a miss enters its explicit guarded writer path to retain the intent before model publication. A private `VerifiedJournalIntent` binds the actual admitted revision and exact preparation. An exact retained admission requires both the canonical transaction receipt and actual revision transition verification. This token does not reserve a transaction or guarantee that the lane remains current.

`commit_with_journal` uses shared core `SessionOwner` pair services, also used by generic record sessions; intent lookup/admission uses its common single-request services. The journal outcome has a fixed-width model-CID slot; all adapter request containers and frames are staged before entering the writer. The adapter supplies the slot location without exposing its framing rules to the core. Only the core's fixed internal stamp binds the actual model CID into the prebuilt frame. It does not invoke host code or perform nested repository access. Core encoding, hashing and bounded storage allocation remain the core writer's responsibility.

If completion transaction reuse, either branch predicate or any combined bound fails, the fresh model and outcome are both aborted. The previously durable intent and any unrelated existing transaction remain retained. An error does not acknowledge editor consumption or prove that an uncertain storage operation failed; existing storage-health and retirement rules still apply.

## Historical verification and retry

`retained_journal_receipt` performs no fresh publication or state adoption. Success requires actual native transition verification against the private original baseline and actual completion transition verification with the exact observed model CID, under the captured full local capability. A model receipt alone is insufficient. A model-only retained save is refused as incomplete journal progress; this path does not silently publish a missing outcome or change transaction identities.

A hit is checked before current native-base or consumed-index-patch guards. It can acknowledge the same historical local facts after later model and journal edits without rewinding either cursor, the derived index or active work. An indexed patch is consumed only after a genuinely fresh paired durable acknowledgment. A competing exact writer between the initial lookup and writer is handled as a verified historical retry.

Two exact retained requests prove corresponding historical local facts. They do not certify that independently written requests originally shared one native transaction. A miss specifically observes no exact model receipt and therefore establishes no paired success. It does not prove that the completion transaction is absent: completion-only prior state is refused by the atomic writer without publishing the missing model. The observation reserves no identifiers and cannot authorize cancellation. Final cancellation requires an exclusive cross-process submit/cancel protocol or an atomic absence predicate with the cancellation transition.

Ordinary native sessions retain their existing dirty-archive compatibility. Indexed sessions require their existing clean Saved baseline and complete index/native cursor consistency. Neither restriction is silently changed by journaling. Reconstructing preparations after restart requires the original immutable baseline and exact original batch. Deleted-branch cold recovery, pending/completed discovery and durable editor consumption require qualified recovery operations; retrying a write is not a read-only recovery API.

## Resource and proof scope

Journal preparation preflights encoded lengths and reserves conservative payload and metadata staging on the same native pending ledger before allocating retained buffers or canonical-request scratch. Journal limits and the session's shared pending limits both apply. Model preparation, index staging, journal preparation and the fixed returned intent-token lease remain charged while their opaque owners live. Caller-owned input buffers, allocator capacity slack, core writer caches and process RSS are separate scopes.

Both actual requests together must fit the handle's configured core change-count and replacement-byte bounds, and each request must fit its ordinary value/message limits. Journal settings do not widen native, index or core limits. A local acknowledgment remains unattributed draft evidence, not a verified human identity, shared confirmation, semantic or geometry validation, trusted complete editor capture, permission to clear a newer dirty generation or successful working-file materialization.

The isolated earlier save/recovery experiments use a separate journal profile and retain their own frozen qualification evidence. They are not automatically accepted as private native-journal proof. Profile migration and recovery interoperability must be explicit.

## Atomic-pair qualification checkpoint

All nine local checks pass on the same **233 unchanged Rust/Cargo inputs**. The complete host workspace passes **1,215 tests, zero failures and twelve existing exclusions**, across 92 summaries. Portable core/adapter suites pass **212/81 cases**, with no failures or ignores. Formatting, strict host/portable lint, Windows GNU strict all-target lint, Android ARM64 workspace compilation and portable core/adapter WebAssembly compilation pass. Compilation is separate from target-runtime qualification; the native credential-store mutation was not repeated and no hosted CI ran.

The **25 additions** comprise six codec tests, six private paired-proof tests and thirteen public native/indexed tests. They cover canonical reconstruction across all seven native namespaces, exact completed-frame and decode staging bounds, malformed/unsupported input, durable intent before publication, actual transaction collisions, both stale branches, aggregate core quotas, shared lease release, full-capability/witness refusal, ordinary dirty archives, separate physical repositories with identical public context, real close/reopen and exact re-preparation, both partial-retention directions, historical retries after index-patch consumption and later adoption, and a deterministic competing exact pair between lookup and writer. Complete raw-state and independently rebuilt reference-index oracles check actual publication. Two explicit adversarial legacy-read-only fixtures preserve genuine model and matching completion headers but forge the completion result root or remove its newly written blob; actual transition verification refuses them. These fixtures do not qualify protected-storage corruption recovery.

The initial focused adapter run passed 370 cases before the final completion-only regression was added; that added case passed independently and is included in the final 1,215-case workspace. No new latency, scale, process-interruption, physical power-loss or other-platform runtime result is claimed. All earlier benchmark reports remain unchanged. Pending/completed journal discovery and higher-level recovery-session construction, deleted-branch cold recovery, queue scheduling, actual editor capture/consumption, materialization, permanent identity, evolving-codec migration, authenticated shared operation and the remaining [unresolved contracts](OPEN-QUESTIONS.md) require further implementation and qualification. See [implementation status](IMPLEMENTATION.md) for the broader remaining requirements.

## Read-only intent qualification

All **nine local checks pass on 234 unchanged Rust/Cargo inputs**. The complete host workspace passes **1,232 tests, zero failures and twelve existing exclusions**, across 92 summaries. Portable core/adapter suites remain **212/81 cases**, with no failures or ignores. Formatting, strict native/portable lint, Windows GNU all-target strict lint, Android ARM64 workspace compilation and portable core/adapter WebAssembly compilation pass. These compilation checks remain separate from runtime qualification.

The **17 additions** comprise nine private proof cases and eight public native/indexed cases. The focused adapter suite passes **388 tests**, with no failures or ignores. Actual empty-lane misses preserve database, witness, backup and pending usage. Genuine historical stages remain eligible after newer heads and consumed index patches. Exact fixed-token byte/count bounds, repeated lease release, foreign physical/session owners, full-capability/witness refusal and actual close/reopen with exact original re-preparation are checked. Two explicit adversarial legacy-read-only fixtures preserve matching genesis-stage headers but forge their result root or remove the pending BLOB; mandatory transition verification refuses and retires access. They do not establish protected-storage corruption recovery.

Both returned branches finish with a health/full-format check. The tests exercise capability/witness refusal before the operation; they do not claim a deterministic injected mid-method capability race. Source review confirms the final guards. No fresh writer is invoked on a miss. An intent token proves only the exact historical stage: model completion, queue ownership, durable cancellation and editor consumption remain separate. No hosted CI, additional credential-store mutation, new performance measurement, physical power-loss or other-platform runtime qualification ran; earlier benchmark files remain unchanged.


## Selected recovery owner

The [selected native-save recovery owner](SELECTED-NATIVE-SAVE-RECOVERY.md) reconstructs one explicitly selected retained journal revision through actual native preparation and verified-intent lookup. Opening is read-only; continuation is a separate atomic guarded action. It preserves the original request and transaction identities, refuses implicit model-only repair and does not consume an external editor cursor. It supplies no pending-queue discovery, cancellation authority or automatic working-file adoption.
