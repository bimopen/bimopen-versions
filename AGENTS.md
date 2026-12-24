<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# BIMopen Versions contributor instructions

- Implement the core library, CLI, local service, and BIMopen Versions-owned adapters in Rust. Required host-specific bindings need a documented design decision.
- Write source identifiers, comments, documentation, tests, CLI messages, and commit messages in English.
- Never name, link to, or compare BIMopen Versions with proprietary software in repository files, issues, commit messages, or published history. Describe requirements and tradeoffs independently.
- Use signed commits. Do not disable signature requirements to bypass a failure.
- Preserve complete replicas, retained history, and offline operation. Do not weaken them silently for performance.
- Follow `docs/SPECIFICATION.md` and track unresolved contracts in `docs/OPEN-QUESTIONS.md`. Do not claim proposed features are implemented or unexecuted tests have passed.
- Keep original third-party evidence separate from maintained project content. Preserve applicable notices and do not relicense external code.
- License BIMopen Versions-owned implementation and maintained documentation under `AGPL-3.0-or-later`. Rust packages must declare or inherit this SPDX expression.
- Give each BIMopen Versions-owned source file the `SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>` and `SPDX-License-Identifier: AGPL-3.0-or-later` headers. Use the file's native comment syntax. Keep generated and binary files covered by `REUSE.toml`.
- AI-assisted contributions require the same review, testing, and qualification as other contributions.
- Target all operating systems and as many BIMopen-supported platforms as practical. Keep portable logic separate from storage, transport, credential, and editor integration backends; record cross-checks separately from runtime qualification.
