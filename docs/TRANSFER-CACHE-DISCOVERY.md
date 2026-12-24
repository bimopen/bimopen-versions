<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Read-only transfer cache discovery

These filesystem APIs require the native exchange feature on a non-WebAssembly target. Discovery provides operational observations of an existing private transport cache. It never initializes a cache, cleans interrupted files, promotes a plan, resumes removal, synchronizes a receipt, reconstructs an archive or opens a project repository. Cache identity, content hashes and origin labels do not establish user identity or native admission authority.

Both APIs acquire the existing nonblocking exclusive cache lock once and retain the private ancestry, ownership, type, Unix permission and hard-link checks used by receivers. A live cooperating receiver or maintainer causes a busy refusal. A missing root is refused without creating directories or a lock file. Reading may affect filesystem access metadata; no explicit cache-content or control-file write is performed.

## Transfer listing

```rust
list_cache(cache, transfer_limits, discovery_limits, after)
```

The library validates the entire bounded present cache before selecting an exclusive content-ID page. Each present shared chunk is read and hashed once, independent of how many transfer manifests reference it. Every present manifest is bounded, decoded and matched to its exact canonical transfer identity. Its fixed descriptor count is checked against the remaining aggregate reference budget before the decoded vector is allocated. Present assembled archives are validated against every chunk range and the expected end of file. A pending maintenance plan additionally requires the whole-file guard digest.

Each returned transfer descriptor includes its exact `id`, `project`, bundle `checksum`, total bytes/chunks, retained/missing chunk counts, `transport_complete`, `assembly_present` and `assembly_verified`. A model delta reports its committed `delta_head`. A complete replica backup reports its `replica_snapshot`. These fields identify interrupted fetches. A retained count means the current cache contains the descriptor's exact hashed chunk with the expected length. A missing chunk remains missing; listing never downloads or reconstructs it. Shared or duplicate descriptors count per manifest while their cached file is hashed once.

`transport_complete` means all described chunks were present and verified during this observation. It does not mean native staging, project validity, publication, integration, authenticated authorship or durability was proved. A present assembly is independently verified for its stated transport framing. Full native verification remains necessary before import.

`next` is the last returned transfer ID when another page exists. Pass it as `after` to continue. A page cap limits descriptors and output, not input verification: every invocation still scans the complete bounded cache under one lock. Reports are captured observations; another process may change the cache after the owner closes. Pagination has no retained snapshot token across calls. For model deltas,
`observe_cached_model_deltas` can retain a bounded metadata observation
for multiple calls to `CacheObservation::page`. No cache lock or payload
files are kept open between pages. The [editor protocol](EDITOR-STDIO.md#receive-remote-history-during-an-edit)
holds one such observation per connection; intake still verifies current
cache contents.

During a recognized pending retirement, listing compares present file hashes and required retained inventory with that exact plan. Planned removals may already be absent. If the selected transfer's manifest or directory is already removed, it is not fabricated as a valid row; `omitted_pending_transfer` identifies the pending plan's selected transfer separately. Unknown additions, unplanned missing retained content or changed guarded bytes are refused. This consistency check grants no permission to remove files and performs no continuation.

A completed historical receipt does not describe the current lifetime of an immutable transfer. A receiver may have recreated the same transfer after retirement; listing inspects and reports its current bytes normally. Discovery never reruns old removals.

## Maintenance observations

```rust
maintenance_status(cache, transfer_limits, discovery_limits)
```

This API intentionally bypasses the ordinary receiver opener's pending-maintenance refusal while preserving its existing lock/private-directory boundary. It checks only the bounded canonical control state and recognized root layout, rather than claiming to verify all remaining payload files.

`published` is absent when no retained maintenance checkpoint exists. Otherwise it reports the observed `pending` or `completed` phase, exact request (`operation`, expected predecessor and action), checkpoint identity, planned removal counts and selected retired transfer. `unpublished` separately reports a recognized complete private plan temporary that has not been promoted. Compatible predecessor context is checked; neither field is automatically chosen as authority to run a queue or resolve work.

`remaining_files_verified` is always `false`. Removal counts are plan claims, not a newly measured count of deleted or remaining files. A successfully decoded completed phase is an observation of bytes; **it is not a durable acknowledgment**. Status never calls synchronization. After a lost response, submit the exact request through the explicit maintenance API when a durable re-acknowledgment is needed. That existing retry path performs its own synchronization and must retain its historical-receipt guards.

A pending plan or private temporary is inspectable without repairing it. A truncated, malformed, noncanonical, unsafe or wrong-context control file causes a diagnostic refusal and remains unchanged. A partial initial control write may therefore prevent discovery of that cache until explicit operator intervention; the reader does not discard corrupt bytes. Unknown root control names are likewise preserved/refused. Status does not certify unrelated chunks or assemblies: use listing or native verification for their respective checks.

## CLI

```sh
bimv exchange transfer cache-list CACHE --limit 100
bimv exchange transfer cache-list CACHE --limit 100 --after LAST_TRANSFER_ID
bimv exchange transfer maintenance-status CACHE
```

List output is under `result.cache`; status is under `result.maintenance`. Both commands retain `model_branches_updated: false` and `verified_user_identity: false`. They produce no project changes and require no expected-head or transaction guard because they publish nothing.

| Option | Default | Bound |
|---|---:|---|
| `--limit` / `--max-output-transfers` | 100 | Transfer descriptors in one page |
| `--max-discovery-output-bytes` / `--max-output-bytes` | 1 MiB | Complete successful CLI JSON stdout, including envelope, flags and newline |
| `--max-discovery-scanned-files` | 200,000 | Present content files verified by listing |
| `--max-discovery-reference-edges` | 1,000,000 | Aggregate decoded manifest descriptors |
| `--max-discovery-hash-bytes` | 2 GiB | Content-file verification bytes |
| `--max-control-bytes` | 16 MiB | Aggregate published plus unpublished control bytes |

Library `max_output_bytes` bounds the compact serialized report itself. The CLI additionally counts its complete successful stdout envelope; error diagnostics are separate. Zero output rows are refused for listing. Control bytes are additionally intersected with the transfer manifest-byte ceiling. A published checkpoint and a private temporary share that aggregate control allowance rather than each receiving a fresh allowance.

For listing, distinct chunks and manifests each contribute their length once to the content-byte budget; present assemblies contribute once for range verification and a second time only when a pending maintenance plan requires the whole-file guard digest. A remaining assembly of an already partly removed selected transfer contributes one guard-hashing pass. Every present content file contributes once to the file count. Manifest reference work has a separate aggregate count. Maintenance status performs no payload scan and therefore does not claim to consume or prove content-file/hash/reference budgets; its control frame and output budgets remain enforced.

Transfer `Limits` continue to bound retained chunk counts/bytes, chunk sizes, transfer counts, per-manifest descriptor counts, per-file metadata/assembly sizes and the cooperative operation deadline. Control JSON parsing and canonicalization are bounded separately by the encoded control allowance. These are independent logical limits, not physical disk reservations, an RSS ledger or preemption of an individual filesystem call. No network transport, authentication, garbage collection, project publication or physical power-loss qualification is introduced by discovery.
