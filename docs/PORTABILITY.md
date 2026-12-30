<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Portability

BIMopen Versions targets all operating systems and, wherever practical, the platforms supported by BIMopen. Support must be tracked separately for the portable model core, native repository, CLI, transport/service, credential storage, and editor integration. A successful cross-compilation check is not runtime or durability qualification.

## Initial target matrix

| Platform | Intended role | Current verification boundary |
|---|---|---|
| Linux x86-64 | Core, native repository, CLI, future service/worker | Local compilation, functional tests, process-termination recovery, and synthetic storage measurements. |
| Windows x86-64 | Core, native repository, CLI, future service/worker | The exchange crate, including catalog history changes, cross-checked locally for GNU and MSVC; native tests passed in the initial CI run. |
| macOS | Core, native repository, CLI, future service/worker | Native build and tests passed in the initial CI run; performance not measured locally. |
| Android ARM64 | Embedded core and repository; constrained worker where useful | The exchange crate, including catalog history changes, cross-checked locally; device filesystem, power-loss, background execution, and keystore tests still required. |
| Browser WebAssembly | Portable model core; future persistent replica and editor integration | Core and exchange crate cross-checked locally without native storage. No browser durable-replica backend yet. |
| iOS ARM64 | Embedded library feasibility | Library cross-check passed in CI; device, credential, lifecycle, and distribution qualification pending. |
| Other native Rust targets | Library and services where dependencies permit | FreeBSD cross-check passed in CI. Other architectures require declared evidence, not inferred support. |

The initial CI run (run 39923421066) passed all five jobs for implementation commit `5528f91`. Later changes require their own passing run. Mobile and browser nodes need not host an unrestricted long-running voter or worker service to use the library.

### Current editor client and CLI cross-check

At source commit `e571bb9`, locked offline `cargo check` with Rust 1.99
passed for `bimv-editor-client` and `bimv-cli` on
`x86_64-pc-windows-gnu`, `x86_64-pc-windows-msvc`,
`aarch64-apple-darwin` and `aarch64-linux-android`. The client also
passed on `wasm32-unknown-unknown`, with the portable protocol types
and no native repository backend. This covers compilation of the
client APIs for record history, local revert, branch integration and
conflict resolution. The checks did not link or execute binaries on
any of those targets. In a browser the client needs host-provided I/O.

### Consolidated local cross-check

At commit `be9bfd0`, Rust 1.99.0 on Linux x86-64 passed locked,
offline workspace `cargo check` for `aarch64-linux-android`,
`x86_64-pc-windows-gnu`, `x86_64-pc-windows-msvc` and
`aarch64-apple-darwin`. On `wasm32-unknown-unknown`, the core, BIMopen
adapter and exchange crate passed with default features disabled, and
the credentials crate passed with its default features. These checks
cover compilation only. They neither link nor run the applications on
those targets. The installed toolchain did not include iOS or FreeBSD,
and this run did not verify the minimum supported Rust version.

## Backend boundary

`bimv-core` exposes backend-neutral immutable tree operations, canonical identifiers, and portable identity/action verification. Signing sessions use caller-supplied monotonic durations and have no native timer or protected-key-store dependency. The default `native-store` feature adds the native transactional repository on non-WebAssembly targets. Disable default features to use the portable core independently. The CLI, persistent authority journal, and signed local-realization writer currently require the native backend. Exact edit packages, normalized descriptors, typed resource codecs, and draft-request preimages compile without native storage. Native signed local application is implemented with a separate declared-closure boundary; the separate protected software-credential crate supplies desktop adapters, while native provider runtime, browser trust persistence, shared admission and platform durability remain separately unqualified. A passing earlier CI run must not be treated as evidence for later signed-realization changes.

The [archive transfer/cache lifecycle](RESUMABLE-TRANSFER.md), [native inventories](REPLICA-INVENTORY.md), [paired inventory differences](PAIRED-REPLICA-INVENTORY.md) and [selected native-save recovery owner](SELECTED-NATIVE-SAVE-RECOVERY.md) require the native repository feature on non-WebAssembly targets. They are not browser persistence or transport implementations. Cache ownership uses an operating-system file lock; Unix private-mode and directory-synchronization behavior and Windows reparse-point checks have distinct boundaries. Local functional evidence, target compilation and filesystem/runtime qualification remain separate; no cache or inventory API inherits a portable power-loss guarantee. Explicit [cache maintenance](TRANSFER-CACHE-LIFECYCLE.md) changes transport artifacts, not project history. The [cache discovery commands](TRANSFER-CACHE-DISCOVERY.md) and [paired inventory CLI](PAIRED-INVENTORY-CLI.md) have the same native-only boundary. Read-only observation is separate from durable maintenance acknowledgment, native intake and authenticated network synchronization.

A browser implementation needs a qualified asynchronous persistence and recovery backend, capacity/eviction handling, and real restart tests. An in-memory tree cannot be advertised as a complete durable replica. It must not inherit the native backend's storage guarantees merely because model logic compiles.

The [adapter contract](ADAPTER-CONTRACT.md), canonical declaration/record codecs, reusable conformance harness, opaque file codec, binary-difference diagnostic and shared whole-record decision kernel compile without `native-store`, including for WebAssembly. Byte/record access, a monotonic clock and cancellation are supplied by the caller; these modules do not open host paths or create a browser persistence backend. `adapter::native` separately requires the native repository and provides checked snapshots, stateless batch preparation/commit and advancing generic record sessions with shared owner/retention/publication services, including fixed-width atomic model followups. Host codec, editor and filesystem qualification remains specific to each adapter/backend.

BIMopen's raw `ModelAdapter`/`SnapshotRecordSource` view is portable and borrows the caller's in-memory rows. Its retained projection-1 `LegacyRecordSource`, shared `SessionOwner` and preflighted native repository enumeration require native features. The reader and existing session wrappers retain their distinct validation boundaries; none supplies browser persistence, editor capture or target-runtime durability by compilation alone.

## Qualification requirements

- Keep canonical byte order, lengths, IDs, and content hashes platform-independent; verify shared vectors.
- Use portable branch names as database keys, not filesystem paths. Never derive authority from paths or platform user names.
- Qualify exclusive ownership, atomic commit, disk-full handling, directory creation durability, and recovery on each filesystem/runtime.
- Native commits request immediate database durability. The initial implementation explicitly syncs new repository directories on Unix. Equivalent directory-entry persistence on other platforms remains a qualification task.
- Define platform credential-provider adapters without placing private keys in the repository.
- Specify lifecycle behavior, suspend/resume, worker budgets, and cancellation on resource-constrained devices.
- Keep authoritative history and resources available offline; surface capacity or eviction risk rather than silently weakening complete-replica semantics.

See [implementation status](IMPLEMENTATION.md) and [open contracts](OPEN-QUESTIONS.md).


## Credential provider targets

`bimv-credentials` isolates protected software signing from portable public verification. Default native adapters select Linux Secret Service, local Windows Credential Manager, and local non-synchronizing macOS Keychain storage. Android, iOS, FreeBSD, browser/WASM and other unqualified targets return explicit native-provider unavailability. The crate can be built without native features for an injected host store. A successful desktop compile or fake-store test does not verify store availability, account protection, native prompts, cancellation, reboot persistence or suspend behavior. Selected desktop stores hold software seeds; hardware-protected nonextractability is not implemented. See [credential lifecycle](CREDENTIAL-LIFECYCLE.md) and the [provider boundary](../crates/bimv-credentials/README.md).

## Independent host trust targets

`bimv-trust` is a native account-state backend, separate from portable root/checkpoint verification in `bimv-core`. Unix protection checks exact account ownership, owner-only modes, hard links and ancestor replacement rights. It supports protected system ancestor aliases through bounded ordered target expansion while rejecting unsafe original or intermediate locations and final-directory aliases. Windows uses safe host bindings for explicit current-user ownership of new files and owner-only protected ACLs, rejects reparse points and unsafe ancestor replacement rights, and writes the redo witness through an atomic write-through replacement. Existing files are validated without repairing ownership; only documented non-authorizing descriptor metadata is normalized when comparing otherwise exact ACLs. Unsupported protection fails closed. The native store is not a browser persistence backend. Compilation, functional platform CI and physical filesystem/reboot qualification are separate evidence levels; neither safe bindings nor a cross-check certifies native durability.

### Cross-target compilation of editor conflict inspection

At `3c5d7b7`, the locked offline workspace and all Cargo targets
passed `cargo check` with warnings denied for Windows x86-64 GNU and
MSVC, macOS ARM64, and Android ARM64 and x86-64. The portable core,
BIMopen adapter, exchange, and Rust editor client also passed on
`wasm32-unknown-unknown` with default features disabled.

This covers compilation of the exact conflict-alternative protocol,
including portable record commitment verification in the client. The
temporary build directory was removed. Native runtime, installers and
operating-system credential provider behavior were outside this run.

### Cross-target compilation of localized diagnostic codes

At `5702337`, a locked, offline check of all CLI and editor-client Cargo
targets passed with warnings denied for Windows x86-64 GNU and MSVC,
macOS ARM64, and Android ARM64 and x86-64. The portable core and editor
client passed on `wasm32-unknown-unknown` with default features disabled.
Linux Clippy on all targets for the core, CLI, editor client and trust
crate also passed with warnings denied, as did workspace formatting.
The disposable build directory was removed. These checks cover
compilation and linting. Native execution and translated host
interfaces have separate qualification requirements.
