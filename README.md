**BIMopen Versions** is version control for BIM: save versions, work on branches, compare and integrate changes. The command is `bimv`.

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# BIMopen Versions

BIMopen Versions began as a collaboration and version-control system for BIMopen. It is written in Rust as an independent library and command-line application, with the intention of supporting other CAD and BIM software through format adapters.

**BIMopen Versions is experimental and incomplete.** It currently supports local, record-level version control and explicit exchange between replicas.

## What you can do today

- Save versions of exported BIMopen models, browse history and work on separate branches.
- Compare added, changed and removed records. Integrate supported changes and resolve record conflicts by choosing or editing a record.
- Archive, compare and reconstruct supported BIMopen **2027** files, preserving saved rows, resources and the journal. [2027 format and adapter](docs/BIMOPEN-ADAPTER.md#native-2027-archive)
- Back up and restore local history, exchange portable bundles offline and resume supported transfers over SSH.
- Open a local browser view and compare revisions in 3D when the adapter supplies compatible scenes for both revisions.

For [multi-file projects](docs/PROJECT-ARTIFACTS.md), you can exchange a
model and its documents in one offline pack, including both sides of a merge.
Use `bimv inventory pull LOCAL PEER --dry-run` to preview a pull between
two trusted local copies. Omit `--dry-run` to advance the local branch
or save divergent work on a separate branch for review.
Find incoming branches with `bimv inventory branches LOCAL --received-only`
and read their history with `bimv inventory log LOCAL --branch NAME`.
You can [create a working branch or fast-forward](docs/PROJECT-ARTIFACTS.md#review-and-integrate-retained-revisions)
to an already received revision without transferring the files again.
An experimental [SSH watcher](docs/RESUMABLE-TRANSFER.md#follow-a-published-inventory-branch-over-ssh)
can follow a published branch and retain incoming revisions for review.
On transfer, the receiver checks history and file integrity. Design validation remains
the responsibility of the host application.

## What is still missing

The BIMopen plugin workflow, live shared editing, shared replica completeness and protected publication remain unfinished. Record-level integration requires separate validation of geometry, dependencies and design rules. Full model reference coverage, large real-world project qualification and runtime verification across supported platforms remain open. The [implementation status](docs/IMPLEMENTATION.md) records current limits and evidence.

## Build and try

```sh
cargo build --workspace --locked
cargo test --workspace --locked
cargo run -p bimv-cli -- --help
```

### Try a 2027 model locally

Use `target/debug/bimv` if `bimv` is not on your path. Set `MODEL_FILE`
to a closed or exported BIMopen 2027 `.bpr` file. The project and
transaction IDs below are example values for a fresh local repository.

```sh
PROJECT_ID=00000000000000000000000000000001
TRANSACTION_ID=00000000000000000000000000000002
bimv init model-history --project "$PROJECT_ID"
bimv bimopen archive import model-history "$MODEL_FILE" --transaction "$TRANSACTION_ID"
bimv bimopen history model-history
```

The import reports a revision ID. To check a particular saved state,
set `REVISION` to that ID and run `bimv verify model-history --revision "$REVISION"`.
Use `bimv bimopen archive export model-history "$REVISION" restored.bpr`
to reconstruct it in a new file. The [adapter guide](docs/BIMOPEN-ADAPTER.md)
covers the archive limits and the older native record integration workflow.

Run `bimv web model-history --project "$PROJECT_ID"` to browse the local
project and its branches. With compatible adapter scenes attached to
both revisions, Compare in 3D highlights added, modified and removed
elements. The viewer also offers element selection, properties and a
section box. Use `bimv web --workspace <manifest>` for several local
repositories. [Local web view guide](docs/LOCAL-WEB.md)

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

BIMopen Versions is developed with the assistance of artificial intelligence. AI-assisted contributions require the same review, testing and qualification as other contributions. Automated checks and agent reviews do not replace independent human review.

Project content, including comments, documentation, CLI messages and commit messages, is written in English. Contributions must preserve the documented correctness, durability and compatibility requirements. Commits must be signed. See [contributor instructions](AGENTS.md).

## License

AGPL-3.0-or-later, matching BIMopen. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
