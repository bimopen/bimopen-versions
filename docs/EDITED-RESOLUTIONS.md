# Edited native conflict solutions

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

BIMopen Versions can retain an explicit edited whole-record solution alongside the base, local, alternate and deletion choices. Integration workspace profile 4 and native rebase adapter profile 2 opt into this capability. Existing workspace profiles 1–3, native rebase adapter 1 and their encodings remain unchanged. This is experimental local, unattributed operation; it does not authenticate a person or implement shared admission.

An edited solution contains an exact native `RecordKey` and complete raw value. Element, Type and View placement can change only while preserving the conflict's exact local `u64` identifier. Every other record must keep its exact namespace/key. A zero-length opaque resource remains a resource; `delete` is a separate choice. Saved element values include their version-1 element envelope and matching identifier. Unknown fields are retained exactly when included in the supplied replacement; BIMopen Versions does not reconstruct missing fields or infer a new identity.

The adapter validates supported native codec 2 framing, matching local identifiers, clean Saved state, mandatory metadata, unique Element/Type/View placement and aggregate record/byte limits. It checks the combined candidate, not only individual edited rows. These checks do **not** establish permanent identity, complete references, geometry or editor validity. Finalization and replay still require explicit `--allow-unvalidated`. Reference findings never replace private preparation or authorize publication.

## Integration and retained history

As with integration profile 3, explicitly enable local merge history with `storage enable-merge-dag` before using workspace profile 4. Native rebase additionally uses the explicit event capability described in [controlled rebase](CONTROLLED-REBASE.md); creating an edited decision never performs either migration implicitly.

The portable `resolution::{RecordResolution, RecordResolutionChoice}` types own replacements. `merge::apply_record_resolutions` independently reconstructs a complete snapshot candidate from actual source snapshots, without accepting a serialized plan as evidence. `PreparedNativeIntegration::prepare_record_candidate` instead consumes the private bounded preview and produces a separately leased projected candidate request. Caller-owned input/output snapshots are distinct from outstanding prepared-operation allowances.

`workflow::edited` offers `EditedIntegrationSession` and cold-open start/inspect/resolve/finalize functions. It uses dedicated version-4 state, decision, candidate and transaction domains. The logical whole-record classifier remains profile 2: edited choices change resolution capabilities, not the meaning of a conflict. Candidate commitments bind the exact endpoints, private plan, canonical request and complete edited choices, even when different choices produce identical model bytes.

Partial choices and replacements remain durable on the workspace branch. Each historical decision is revalidated against the exact source context; old edited values remain in immutable history. Finalization atomically publishes a genuine multiple-parent model result and finalized workspace status. A stale target or workspace rejects publication. Exact historical retries return the retained operation after later heads and do not reapply it. Source-deleted backup/restore retains source revisions and edited decision bytes; broader backup/storage qualification remains in the durability plan.

```sh
bimv bimopen integrate --edited start project.bimv review --base BASE --ours OURS --theirs THEIRS --expected-target-head OURS --transaction TX
bimv bimopen integrate --edited inspect project.bimv review
bimv bimopen integrate --edited resolve project.bimv review --expected-head WORKSPACE --conflict CONFLICT --choice edited --record-key-json replacement-key.json --raw-file replacement.raw --transaction TX
bimv bimopen integrate --edited impact project.bimv review --dependents-of 42
bimv bimopen integrate --edited finalize project.bimv review --expected-head RESOLVED --transaction TX --allow-unvalidated
```

The uppercase tokens represent actual immutable IDs or transaction IDs. For example, `replacement-key.json` can contain `{"element":"42"}`. The raw file contains the entire replacement native value, rather than a textual patch. Key/raw inputs must be bounded regular files without symlinks. Input flags require `--choice edited` and profile 4. `--edited` cannot be combined with `--incremental` or `--dag`; other choices remain available within profile 4.

Inspection returns bounded conflict and resolution samples. Edited choices are summarized by key, raw length and SHA-256, with no raw payload printed. The library's owned inspection/choice data remains available to a host integration; a displayed summary is not a reusable decision payload.

## Edited native replay

`rebase_edited::NativeRebaseSession` mirrors the existing native replay facade under explicit adapter profile 2. Start a generic guarded LinearSource operation using a plan with `adapter_profile: 2`, `native_codec: 2` and `projection: 1`, then select `--adapter-profile 2` on native commands. Default native commands retain adapter 1. Mixed workspace, adapter and decision formats refuse; there is no automatic upgrade of retained decisions.

```sh
bimv bimopen rebase inspect project.bimv --genesis GENESIS --checkpoint CHECKPOINT --adapter-profile 2
bimv bimopen rebase decide project.bimv --genesis GENESIS --checkpoint CHECKPOINT --adapter-profile 2 --resolutions-json choices.json --transaction TX
bimv bimopen rebase impact project.bimv --genesis GENESIS --checkpoint DECIDED --adapter-profile 2 --dependents-of 42
bimv bimopen rebase apply project.bimv --genesis GENESIS --checkpoint DECIDED --adapter-profile 2 --model-transaction MODEL_TX --completion-transaction COMPLETE_TX --allow-unvalidated
```

An owned JSON choice has the following form; `raw` contains the real complete byte sequence for that value:

```json
[{"conflict":"CONFLICT","choice":{"edited":{"key":{"element":"42"},"raw":[1,128]}}}]
```

The illustrated bytes are a shape example, not a valid element 42. The CLI requires strict JSON with no unknown/duplicate fields or trailing input. It checks the choice-count slot before deserializing each next choice. Its independent four-MiB JSON-file envelope bounds parsing allocations; the declared owned-byte cap is checked after parsing each bounded choice and before retaining the output vector. Native admission separately precharges retained copies, canonical encoding and prepared tokens. These are different allowances.

Canonical `GBNR` decision profile 2 frames sorted conflict IDs, choice tags, exact key namespace/length and raw value length/bytes. Full count/order/tag/key/UTF-8/length/EOF preflight occurs before input-derived decode allocations. Hard codec bounds are 65,536 choices, 16 MiB total payload and 4,096 bytes per key; configured limits may be smaller. Context domain version 2 binds the guarded genesis, exact replay step and the decision's actual introduction predecessor. The embedded logical classifier remains profile 2. The previous `GBNR` profile-1 bytes are neither rewritten nor interpreted as edited decisions.

A changed candidate and its original-to-reapplied mapping publish atomically. If the complete edited overlay equals the mapped parent's model, private evidence selects a genuine core Skip: no unchanged-manifest model revision is minted. Reusable source-baseline evidence advances only after acknowledgement. Historical checkpoint retries reopen their own exact baseline under the shared pending budget and never rewind the live cursor. Full selected core history/closure verification still occurs; this is not an end-to-end delta-only replay claim.

## Inspectable recognized consequences

`impact::inspect` compares a before snapshot and explicit candidate using the [recognized-reference profile](NATIVE-REFERENCES.md). Both complete audits share one cumulative node/byte/work parser allowance, with graphs retained one at a time. Requested IDs must be strictly increasing. Target count, samples, owned report entries and streamed JSON output have explicit bounds. Caller snapshots, native validation, graph construction and allocator overhead remain separate from report limits.

Each target lists before/candidate direct incoming occurrence counts and bounded source/path samples, including duplicates. Global before/candidate missing-target and wrong-kind findings are retained with truncation flags. Thus deleting or changing the kind of a target can reveal effects on unchanged incoming source records. Ordinary numeric fields are never guessed to be references. The report always states `complete_reference_coverage: false` and `semantically_validated: false`; it is not transitive cascade planning or a certificate.

The CLI impact commands first audit the exact workspace/step, load the complete immutable endpoints and rederive the portable snapshot classifier. They map choices only after matching each logical key, conflict kind and all three exact alternatives. The resulting snapshot is diagnostic input and cannot replace private publication evidence. Reports bind the immutable workspace/checkpoint, source endpoints and plan; they do not promise that a concurrently advancing destination is still current.

Impact is an explicit full-scan operation. It loads complete endpoint/candidate snapshots and can be expensive on large models. It neither maintains an incremental reverse index nor runs on each edit automatically. Zero samples retain exact totals. `--max-reference-*`, native record quotas, `--limit` and `--max-report-bytes` bound their respective work/output scopes; exceeding any bound returns no successful partial impact report.

## Limits and remaining work

Profile-4 integration separately limits encoded decision bytes, complete workspace/history work, cumulative owned copy admission, private preview/candidate bytes and shared outstanding operations. Encoded JSON is counted before allocating a decision buffer; complete decision bytes and all retained copies remain charged. Core configured writer limits are intersected, not silently widened. CLI `--max-edited-decision-bytes` adjusts the encoded decision allowance; larger historical/model/parent work needs its own explicit allowances.

This advances the edited whole-record and recognized-consequence subset of MRG-05. Complete dependency/resource closure, permanent identity, field-level merging, geometry, compensated editor undo, adoption of maintained indexes into integration/replay impact and editor integration remain open. The separate [indexed native-batch facade](INCREMENTAL-REFERENCE-INDEX.md) now maintains the recognized profile, while the impact commands above retain full-scan behavior. So do preserve-merges/signed reapplication, network synchronization, shared review/admission and broader platform/power-loss/long-history/capacity qualification. Test evidence belongs in [implementation status](IMPLEMENTATION.md); historical reference benchmarks apply only to their named source commits and do not measure edited replay or impact latency.
