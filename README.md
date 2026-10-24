<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# GitB

GitB began as a collaboration and version-control system for BIMopen. Its goal is to provide an independent engine that can also be integrated with other CAD and BIM software.

GitB is developed with the assistance of artificial intelligence. AI-assisted contributions are subject to the same review, testing, and qualification requirements as other contributions.

## What you can do today

- Save exported BIMopen version-2 copies as local versions with `bimopen import`.
- Read history and create branches with `bimopen history`, `branch` and `head`.
- Compare saved or journal-overlaid element records with `bimopen diff`.
- Retain conflict decisions and finalize explicit local record integrations with `bimopen integrate`.
- Retain edited whole-record solutions with `bimopen integrate --edited` and native rebase `--adapter-profile 2`; inspect recognized consequences with their `impact` commands.
- Explicitly enable local merge history and retain both model parents with `storage enable-merge-dag` and `bimopen integrate --dag`.
- Run explicitly prepared generic record rebases with `rebase start/status/decision/apply/skip/publish/cancel`; native semantic replay remains unfinished.
- Replay clean BIMopen records with `bimopen rebase inspect/decide/apply`, retained whole-record choices and real empty-result skips; results require explicit structural-only acceptance.
- Inspect recognized native references and direct dependents with `bimopen references`; reports explicitly retain incomplete dependency/semantic coverage.
- Restore an archived model into a new file with `bimopen export`.
- Exchange complete local-draft history with `exchange init/publish/export/import/list`; received model heads require explicit integration.
- Resume interrupted local archive transfers with `exchange transfer prepare/receive/status/missing/import`; final import still verifies complete history.
- Explicitly retire local transfer artifacts and collect unreferenced cached chunks with `exchange transfer retire/collect`; project history remains separate.
- Verify, back up and restore complete retained repository history with `verify`, `backup` and `restore`.

**Status:** experimental implementation. The Rust libraries and CLI provide a first BIMopen native-record adapter, local history, branches, exact record comparisons and new-file exports. Persistent local conflict drafts, explicit record integration and bounded offline history exchange are available. Editor integration, qualified semantic merging and shared collaboration remain unfinished; integrated results are explicitly unvalidated. Separate Rust APIs support bounded native-record batches and complete owned native comparisons after full baseline validation, with explicit guarded adoption into the same local session. File import/export, the CLI's full-snapshot diff and default integration profile 1 still process complete snapshots. Opt-in integration profile 2 reuses a completely validated base and bounded endpoint deltas for clean-saved whole-record plans, persistent choices and atomic finalization. Its reusable Rust facade retains that base validation; each separate CLI invocation with `bimopen integrate --incremental` cold-opens the complete base again. Opt-in integration profile 3 adds true multiple-parent model revisions after explicit repository capability migration; older integration profiles retain their original encodings and result behavior. Opt-in integration profile 4 adds owned edited alternatives and explicit native replay adapter 2 retains edited choices, with bounded read-only recognized-consequence inspection. A separate opt-in indexed Rust session maintains recognized references from checked native batches and explicit clean Saved comparison/adoption; separate opt-in indexed rebase facades maintain the mapped result across guarded native replay. Editor feeds, ordinary integration index adoption and full semantics remain unfinished. See the implementation status for measured evidence and unresolved reliability limits.

**Implementation language: Rust.** All maintained project content, including comments, documentation, CLI messages, and commit messages, is written in English.

GitB is intended to provide an independent core library, a CLI, and an optional persistent local service. Format-specific adapters target BIMopen, IFC, OBJ, glTF/GLB, DWG, and DXF at explicitly qualified support levels. The design preserves complete local repositories, retained history, offline work, USB transfer, and controlled integration.

## Documentation

- [Local CPU execution](docs/PARALLEL-EXECUTION.md): opt-in bounded value hashing, serial fallback, unchanged identities and measured qualification boundaries.

- [Offline exchange](docs/OFFLINE-EXCHANGE.md): complete history, stable received references, exact guards and experimental limits.
- [Resumable archive transfer](docs/RESUMABLE-TRANSFER.md): private bounded caches, missing chunks, exact import guards and complete-history verification.
- [Pinned replica inventory](docs/REPLICA-INVENTORY.md): ordered native descriptors, bounded reads and revalidated navigation checkpoints.
- [Paired replica differences](docs/PAIRED-REPLICA-INVENTORY.md): bounded read-only source-only, target-only and differing native rows.
- [Transfer cache lifecycle](docs/TRANSFER-CACHE-LIFECYCLE.md): explicit guarded retirement and collection, retained retry plans and interruption boundaries.
- [Multiple-parent local history](docs/MERGE-DAG.md): explicit capability migration, true merge parents, bounded graph queries and integration profile 3.
- [Local integration](docs/LOCAL-INTEGRATION.md): three-way alternatives, persistent conflicts, retry and atomic finalization.
- [Edited native solutions](docs/EDITED-RESOLUTIONS.md): retained replacement bytes, profile-4 integration, adapter-2 replay and bounded read-only consequence inspection.
- [Incremental clean-saved integration](docs/INCREMENTAL-INTEGRATION.md): bounded profile-2 previews, persistent whole-record choices, explicit unvalidated finalization and complete-base costs.
- [BIMopen adapter](docs/BIMOPEN-ADAPTER.md): supported native versions, import/history/diff/export, preservation and limits.
- [Incremental reference index](docs/INCREMENTAL-REFERENCE-INDEX.md): privately staged recognized-reference updates, exact incoming counts and bounded native-session publication.
- [Incremental native sessions](docs/INCREMENTAL-NATIVE-SESSIONS.md): validated local record batches, exact preimages/retries and bounded outstanding operations.
- [Native local-save journal](docs/NATIVE-SAVE-JOURNAL.md): private intent binding, atomic model/outcome publication and historical local-fact verification.
- [Selected native-save recovery](docs/SELECTED-NATIVE-SAVE-RECOVERY.md): read-only reconstruction of an exact retained save and explicit guarded continuation.
- [Exact session format guards](docs/SESSION-FORMAT-GUARDS.md): captured local format expectations, transaction boundaries and future-format refusal.
- [Controlled local rebase](docs/CONTROLLED-REBASE.md): explicit event capability, guarded opaque replay, CLI scripting, retained cancellation and atomic publication with exact retries; native model semantics and broader rebase modes remain unfinished.
- [Native-record rebase](docs/NATIVE-REBASE.md): clean replay, persisted choices, atomic completion, empty-result skips and historical retries.
- [Native references](docs/NATIVE-REFERENCES.md): read-only recognized-reference inspection, direct dependents, diagnostic coverage and bounds.
- [Retained reference-event foundations](docs/RETAINED-REFERENCE-EVENTS.md): shared request framing, verification and transfer mechanics.
- [Retained rebase inspection](docs/REBASE-WORKSPACE-INSPECTION.md): exact legacy typed history correspondence and bounded read-only generic closure; private writer preparation is separate.
- [Portable rebase records](docs/REBASE-DATA-CODEC.md): bounded typed data and pure completion templates used by the generic local rebase engine.
- [Native comparison and adoption](docs/NATIVE-COMPARISON.md): complete bounded raw changes, Saved/Recovered summaries, private evidence and explicit in-memory acknowledgment.
- [Incremental identity comparison](docs/INCREMENTAL-COMPARISON.md): bounded library traversal, unchanged-subtree skips and integrity limits; editor feeds remain pending.
- [Next local workflow](docs/LOCAL-FIRST-DELIVERY.md): BIMopen adapter, local versions, comparison, conflicts and offline exchange.
- [Specification](docs/SPECIFICATION.md): inherited requirements and invariants with stable IDs.
- [Architecture](docs/ARCHITECTURE.md): independent Rust library, CLI, service, and format adapters.
- [Open questions](docs/OPEN-QUESTIONS.md): four important ambiguities and ten unfinished implementation contracts.
- [Design supplements](docs/DESIGN-NOTES.md): Git workflows, collaboration workflow requirements, and ifc-git findings; proposals remain identified as proposals.
- [Acceptance scenarios](docs/ACCEPTANCE.md): specified checks, not executed test results.
- [Portability](docs/PORTABILITY.md): target platforms and verification boundaries.
- [Benchmark results](docs/BENCHMARKS.md): consolidated measured workloads, timing boundaries, memory, and qualification limits.
- [Implementation status](docs/IMPLEMENTATION.md): delivered components, test evidence, and remaining work.
- [Persistent authority journal](docs/AUTHORITY-JOURNAL.md): versioned evidence storage, revoked proposals, transactional checkpoint guards, and batch retention.
- [Signed local realization](docs/SIGNED-REALIZATION.md): atomic application, stable branch identities, retained payloads, retries, and profile-3 recovery.
- [Exact edit packages](docs/EDIT-PACKAGES.md): commitments to changes, reads, resources, and empty branch bases.
- [Credential lifecycle](docs/CREDENTIAL-LIFECYCLE.md): signed enrollment, device linking, rotation/recovery, profile-4 history, and protected software-provider boundaries.
- [Independent host trust](docs/HOST-TRUST.md): confirmed roots, automatic policy floors, offline checkpoint evidence, and interrupted policy-write recovery.
- [Identity and actions](docs/IDENTITY-AND-ACTIONS.md): explicit trust, signed controls, historical attribution, and evidence inspection.
- [Integrity and backups](docs/BACKUP-AND-INTEGRITY.md): full inspection, pinned snapshots, staged restore, and resource limits.
- [Model/history durability](docs/MODEL-HISTORY-DURABILITY.md): independent storage floors, read-only diagnostics, explicit completed/proposed-state recovery and remaining qualification limits.
- [Local storage profile](docs/LOCAL-STORE-PROFILE.md): experimental canonical encoding and durability boundary.
- [Reference material and provenance](docs/REFERENCES.md).

## Build and try

```sh
cargo build --workspace --locked
cargo test --workspace --locked
cargo run -p gitb-cli -- capabilities
```

Hosted platform checks are opt-in through the **Rust checks** workflow's manual **Run workflow** action. Pushes and pull requests do not start hosted jobs automatically. Run the local checks above before publishing changes; manual hosted runs are a separate platform qualification step.

The CLI supports `rebase start/status/decision/apply/skip/publish/cancel`, `exchange init/publish/export/import/list`, `exchange transfer prepare/receive/status/missing/import/retire/collect`, `bimopen import/history/diff/export`, `bimopen rebase inspect/decide/apply`, `bimopen references`, local draft commands, integrity and backup/restore, public identity inspection, journal upgrade/control/proposal workflows, exact edit inspection, signed local realization, and explicit protected-credential/public-enrollment operations. Run `gitb --help` for arguments. `commit` saves **unattributed local drafts**; `realize-edit` separately applies verified signed intent to the local opaque model. Authenticated commands require an independently enrolled `--trust-store`; see [host trust](docs/HOST-TRUST.md). Shared admission remains unfinished. See the [implementation status](docs/IMPLEMENTATION.md) before integrating.

## Contributing

Implementation, comments, documentation, CLI messages, and commit messages are written in English. Contributions must preserve the documented correctness, durability, and compatibility requirements. Commit signing is required.

## License

AGPL-3.0-or-later, matching BIMopen. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
