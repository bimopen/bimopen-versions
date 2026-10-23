<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# GitB

GitB began as a collaboration and version-control system for BIMopen. Its goal is to provide an independent engine that can also be integrated with other CAD and BIM software.

GitB is developed with the assistance of artificial intelligence. AI-assisted contributions are subject to the same review, testing, and qualification requirements as other contributions.

**Status:** design and documentation only. The engine has not been implemented or qualified.

**Implementation language: Rust.** All maintained project content, including comments, documentation, CLI messages, and commit messages, is written in English.

GitB is intended to provide an independent core library, a CLI, and an optional persistent local service. Format-specific adapters handle BIMopen, IFC, OBJ, glTF/GLB, DWG, and DXF at explicitly qualified support levels. The design preserves complete local repositories, retained history, offline work, USB transfer, and controlled integration.

## Documentation

- [Specification](docs/SPECIFICATION.md): inherited requirements and invariants with stable IDs.
- [Architecture](docs/ARCHITECTURE.md): independent Rust library, CLI, service, and format adapters.
- [Open questions](docs/OPEN-QUESTIONS.md): four important ambiguities and ten unfinished implementation contracts.
- [Design supplements](docs/DESIGN-NOTES.md): Git workflows, collaboration workflow requirements, and ifc-git findings; proposals remain identified as proposals.
- [Acceptance scenarios](docs/ACCEPTANCE.md): specified checks, not executed test results.
- [Reference material and provenance](docs/REFERENCES.md).

## Contributing

Implementation, comments, documentation, CLI messages, and commit messages are written in English. Contributions must preserve the documented correctness, durability, and compatibility requirements. Commit signing is required.

## License

AGPL-3.0-or-later, matching BIMopen. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
