<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# GitB

GitB began as a collaboration and version-control system for BIMopen. Its goal is to provide an independent engine that can also be integrated with other CAD and BIM software.

GitB is developed with the assistance of artificial intelligence. AI-assisted contributions are subject to the same review, testing, and qualification requirements as other contributions.

**Status:** experimental implementation. The Rust library and CLI provide incremental local drafts, retained public authority evidence, signed-proposal journals, and atomic local realization of exact signed opaque edits with deduplicated resources. A fourth native profile adds signed enrollment/rotation/recovery and permanent project-wide credential bindings, with separate experimental protected software-key providers. Shared collaboration and production qualification are still in progress.

**Implementation language: Rust.** All maintained project content, including comments, documentation, CLI messages, and commit messages, is written in English.

GitB is intended to provide an independent core library, a CLI, and an optional persistent local service. Planned format-specific adapters will handle BIMopen, IFC, OBJ, glTF/GLB, DWG, and DXF at explicitly qualified support levels. The design preserves complete local repositories, retained history, offline work, USB transfer, and controlled integration.

## Documentation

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
- [Local storage profile](docs/LOCAL-STORE-PROFILE.md): experimental canonical encoding and durability boundary.
- [Reference material and provenance](docs/REFERENCES.md).

## Build and try

```sh
cargo build --workspace --locked
cargo test --workspace --locked
cargo run -p gitb-cli -- capabilities
```

The CLI supports local draft commands, integrity and backup/restore, public identity inspection, journal upgrade/control/proposal workflows, exact edit inspection, signed local realization, and explicit protected-credential/public-enrollment operations. Run `gitb --help` for arguments. `commit` saves **unattributed local drafts**; `realize-edit` separately applies verified signed intent to the local opaque model. Authenticated commands require an independently enrolled `--trust-store`; see [host trust](docs/HOST-TRUST.md). Shared admission remains unfinished. See the [implementation status](docs/IMPLEMENTATION.md) before integrating.

## Contributing

Implementation, comments, documentation, CLI messages, and commit messages are written in English. Contributions must preserve the documented correctness, durability, and compatibility requirements. Commit signing is required.

## License

AGPL-3.0-or-later, matching BIMopen. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
