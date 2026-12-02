<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# GitB

GitB began as a collaboration and version-control system for BIMopen. It is written in Rust as an independent library and command-line application, with the intention of supporting other CAD and BIM software through format adapters.

## What you can do today

- Save a version of an exported BIMopen file.
- View its history and work on separate branches.
- Compare added, changed and removed element records.
- Combine local branches while retaining their history.
- Resolve record conflicts by choosing an existing version or supplying an edited one.

The [local workflow guide](docs/LOCAL-FIRST-DELIVERY.md) explains these steps. Complete history can also be transferred through a shared folder or removable drive, backed up and restored. A new machine can [clone a published checkpoint over SSH](docs/RESUMABLE-TRANSFER.md#create-a-complete-replica-over-ssh). Interrupted transfers can resume from verified chunks, including when [watching a configured branch over SSH](docs/RESUMABLE-TRANSFER.md#watch-a-remote-branch). [Undo a local revision](docs/LOCAL-FIRST-DELIVERY.md#undo-a-revision) with a new commit that preserves later work.

When two copies are accessible locally, [incremental pull](docs/OFFLINE-EXCHANGE.md#incremental-local-pull) copies the missing data for one revision. To carry the changes to another computer, create a [portable bundle](docs/OFFLINE-EXCHANGE.md#portable-incremental-bundles) against a revision both participants already have. A recipient can send a small offer file to help GitB find that revision. A [reference-event capsule](docs/OFFLINE-EXCHANGE.md#transfer-a-retained-reference-event) carries the evidence of a published rebase without moving the recipient's branches. It can omit the dependencies of a shared revision.

## Status

GitB is experimental. The record-level collaboration workflow runs from the terminal on exported BIMopen version-2 files. The [2027 archive](docs/BIMOPEN-ADAPTER.md#native-2027-archive) can version, compare and reconstruct the newer table layout. It preserves supported records and resources and can [export the archive, saved state or recovered state](docs/BIMOPEN-ADAPTER.md#export-a-model-state) to a new file. It does not yet provide a button or colored comparison inside BIMopen.

Comparison and conflict resolution operate on records. A conflict-free result still needs model validation: GitB does not yet prove that geometry, dependencies or design rules are correct. The [local review draft](docs/LOCAL-FIRST-DELIVERY.md#start-a-local-review) records proposals and comments against exact revisions. GitB can verify signed comments, transfer them between compatible replicas, optionally record signed importer attribution, and retain local approval evidence. Live shared editing, shared replica completeness and protected publication remain unfinished. Stable operation across platforms, real large projects and physical power loss still requires qualification.

GitB preserves complete local repositories, retained history and offline work. Receiving another participant's history and integrating it into the active branch are separate actions. The implementation's supported behavior, measurements and remaining limits are recorded in [implementation status](docs/IMPLEMENTATION.md).

## Build and try

```sh
cargo build --workspace --locked
cargo test --workspace --locked
cargo run -p gitb-cli -- --help
```

Start with `bimopen import`, `bimopen history`, `branch`, `bimopen diff`, `bimopen integrate`, `bimopen export` and `bimopen deliver`; the workflow guide links their detailed usage. These commands are local: a server or voting cluster is not required.

For a browser view of one local repository, run `gitb web <repository> --project <project-id>`. Use `gitb web --workspace <manifest>` for a local profile with multiple repositories. Choose a branch above the file list and select the model to open the viewer for that revision. Use branch history to open older revisions or compare a revision with its parent. With compatible adapter scenes, Compare in 3D highlights added, modified, and removed elements. Inspect element properties and use the section box to cut through the model. The viewer opens scenes exported by the format host and can retain them locally by revision. See the [viewer design](docs/WEB-MODEL-VIEWER.md) and [local web view guide](docs/LOCAL-WEB.md).

Use [opaque file commands](docs/OPAQUE-FILES.md) to save, compare and restore exact file bytes through the same local history.

Hosted platform checks run only through the **Rust checks** workflow's manual **Run workflow** action. Pushes and pull requests do not start hosted jobs automatically. Local checks and target compilation do not establish runtime qualification on another platform.

## Documentation

- [Local workflow and remaining delivery work](docs/LOCAL-FIRST-DELIVERY.md), [BIMopen file support](docs/BIMOPEN-ADAPTER.md), and [record integration](docs/LOCAL-INTEGRATION.md).
- [Offline exchange](docs/OFFLINE-EXCHANGE.md), [resumable transfers](docs/RESUMABLE-TRANSFER.md), [cache lifecycle](docs/TRANSFER-CACHE-LIFECYCLE.md), and [read-only cache inspection](docs/TRANSFER-CACHE-DISCOVERY.md).
- [Local replica comparison](docs/PAIRED-INVENTORY-CLI.md), [pinned inventory API](docs/REPLICA-INVENTORY.md), and [paired differences API](docs/PAIRED-REPLICA-INVENTORY.md).
- [Architecture](docs/ARCHITECTURE.md), [adapter contract](docs/ADAPTER-CONTRACT.md), [structured workflow commands](docs/STRUCTURED-WORKFLOW-CLI.md), [editor protocol](docs/EDITOR-STDIO.md), [full specification](docs/SPECIFICATION.md), and [unresolved decisions](docs/OPEN-QUESTIONS.md).
- [Project artifacts and format viewers](docs/PROJECT-ARTIFACTS.md) records the planned support for project documents, drawings, images, quantity takeoffs and per-format viewers; this multi-file workspace is not implemented yet.
- [Implementation evidence](docs/IMPLEMENTATION.md), [benchmark results](docs/BENCHMARKS.md), [portability](docs/PORTABILITY.md), and [acceptance scenarios](docs/ACCEPTANCE.md).
- [Local CPU execution](docs/PARALLEL-EXECUTION.md), [credential lifecycle](docs/CREDENTIAL-LIFECYCLE.md), and [independent host trust](docs/HOST-TRUST.md).

Further guides are linked from implementation status and the workflow documents. Format adapters for IFC, OBJ, glTF/GLB, DWG and DXF are planned; their inclusion in the design is not a claim of current file support.

## Development and review

GitB is developed with the assistance of artificial intelligence. AI-assisted contributions require the same review, testing and qualification as other contributions. Automated checks and agent reviews do not replace independent human review.

Project content, including comments, documentation, CLI messages and commit messages, is written in English. Contributions must preserve the documented correctness, durability and compatibility requirements. Commits must be signed. See [contributor instructions](AGENTS.md).

## License

AGPL-3.0-or-later, matching BIMopen. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
