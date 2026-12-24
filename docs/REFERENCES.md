<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# References and provenance

## Maintained documentation

The maintained documents are [Specification](SPECIFICATION.md), [Architecture](ARCHITECTURE.md), [Open questions](OPEN-QUESTIONS.md), [Design supplements](DESIGN-NOTES.md), and [Acceptance scenarios](ACCEPTANCE.md). This English consolidation preserves baseline requirement and acceptance identifiers. Supplementary proposals remain labeled and qualification scenarios are not executed results.

## Research scope

The design covers baseline requirements and invariants, security and durability, library/CLI boundaries, daily Git workflows, collaboration requirements, multiformat adapter profiles, and static inspection of open-source IFC version-control implementations. The [provenance record](PROVENANCE.json) documents requirement coverage.

## Primary research locations

These identify the retained research snapshot, not a claim of current upstream state:

- [ifc-git](https://github.com/brunopostle/ifc-git), inspected commit `04c46e11b1d59f2adf363d290c5b43f6749698ea`.
- [ifcmerge](https://github.com/brunopostle/ifcmerge), inspected commit `0ff5998424ffde472f2bfdc2d6f601cf01e44756`.
- [IfcOpenShell and Bonsai](https://github.com/IfcOpenShell/IfcOpenShell), inspected commit `f44ef5a74df94a3d81d1b9e5c135240785a335bc` in the October 22, 2026 research snapshot.

Third-party manuals and code retain their original terms. None is incorporated as BIMopen Versions implementation by the documentation consolidation.

## License decision

BIMopen Versions adopts BIMopen's license, `AGPL-3.0-or-later`. [LICENSE](../LICENSE) copies the terms verbatim. [NOTICE](../NOTICE) identifies BIMopen Versions-owned materials. Rust package manifests must declare or inherit `license = "AGPL-3.0-or-later"`. This does not relicense third-party research sources or imply that BIMopen Versions uses BIMopen's dependencies.
