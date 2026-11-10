<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Explicit transfer cache lifecycle

This API retires local transport artifacts. It does not open a project repository or modify model branches, retained history, identity stores or admission authority. A transport cache is replaceable; project replicas and export archives remain separate. No automatic eviction runs during intake, status or native publication.

## Selected operations and guards

`gitb_exchange::transfer::maintenance(cache, request, transfer_limits, maintenance_limits)` takes the same exclusive operating-system cache lock as `Receiver`. A live cooperating receiver blocks maintenance, and maintenance blocks new receivers. Existing private ancestry, file ownership, exact Unix modes, regular-file, symlink and hard-link checks still apply. The maintenance API never creates an absent cache or replaces the retained lock.

A request contains a caller-selected `operation` content ID, `expected_previous` checkpoint, and one action:

- `Retire { transfer, collect_unreferenced: false }` removes only that exact manifest's metadata and any verified assembled archive. Cached chunks remain reusable.
- `Retire { transfer, collect_unreferenced: true }` also collects chunks unreferenced by every other retained valid manifest.
- `CollectUnreferenced` explicitly collects chunks unreferenced by every retained valid manifest, without retiring transfer metadata.

The first operation requires no previous maintenance checkpoint. A successor requires the exact checkpoint returned by the preceding completed operation. Request IDs must be fresh for new operations. A selected transfer must exist and its canonical manifest identity must match the selection before a new retirement plan is accepted. No branch name, pathname substring or apparent completion status substitutes for this guard.

## Reference proof and refusal

Before destructive work, maintenance enumerates the bounded cache, validates every retained manifest and all relevant file metadata/content, constructs a complete guarded plan, and checks removal and work limits. An incomplete transfer may legitimately lack cached chunks. Present chunks must have their exact content hash. A chunk remains referenced whenever any retained manifest describes it, whether that transfer has received all its chunks or not. Collection does not infer reachability from local model branches or native repository state.

Unknown names, malformed or changed manifests, corrupt chunks, invalid assemblies, unsafe metadata, interrupted ordinary intake files, and unrecognized state cause a diagnostic refusal. These files are not silently deleted, quarantined or repaired. Empty transfer directories without a provable manifest are also refused by maintenance. This feature supplies lifecycle management for valid cache contents, not a corruption-repair authority.

## Durable plan and retries

Multi-file removal is not an atomic filesystem transaction. A bounded private maintenance checkpoint retains the exact request, guarded file inventory, selected directory and removal counts. It is published before removal. Each planned removal and the final completion marker use synchronization at the supported filesystem boundaries. The canonical checkpoint ends in a numeric phase byte (`0` pending, `1` complete); completion changes only that single byte in place, so no second variable-length control write is introduced after removal. A failure or process death may leave a pending plan and a subset of planned files absent.

Repeat the exact operation, previous guard and action after an uncertain response. A recognized pending plan permits only its selected removals. Before continuing, maintenance verifies remaining guarded content, required retained files and directory inventory, refusing any unexpected addition or change. Missing planned removal files are accepted as prior progress. Strict `Receiver` status refuses a pending maintenance plan; it never resumes or cleans it.

Only the most recent completed checkpoint/receipt is retained. An exact retry of that operation synchronizes the retained receipt and cache directory before returning its historical result, without repeating deletion. Counts describe the original plan, not additional bytes removed by the retry. After an explicitly guarded successor replaces that receipt, an older operation is stale and must not be retried as though it were still current. A later receiver may legitimately recreate the same immutable transfer; replaying an earlier completed operation does not retire newly received state. Start a fresh guarded operation to retire it again.

A truncated initial plan temporary is preserved as a diagnostic refusal before any destructive phase; the implementation does not promise automatic recovery from that pre-deletion window or discard corrupt control files. Recognized complete private plan temporaries have a bounded explicit retry path; status does not resolve them. After publication of a valid pending plan, interrupted removal and the single-byte completion transition have a recognized exact-request retry path. The mechanism covers specified process-death windows and lost responses, but it does not claim portable physical power-loss safety across all filesystems. Hardware, kernel and filesystem synchronization behavior remain deployment requirements. There is no promise to preempt an individual blocking filesystem call.

## CLI

Uppercase IDs are complete caller-supplied content IDs or returned checkpoint IDs:

```sh
gitb exchange transfer retire CACHE TRANSFER_ID --operation OPERATION_ID --expected-empty
gitb exchange transfer collect CACHE --operation NEXT_OPERATION_ID --expected-previous CHECKPOINT
```

Add `--collect-unreferenced` to `retire` to combine selected metadata retirement and proven collection in one plan. Exactly one of `--expected-empty` and `--expected-previous CHECKPOINT` is required. Preserve the exact request before submission; after an interrupted response, resend the same request rather than inventing a new operation ID.

The JSON report includes `operation`, `checkpoint`, `removed_files`, `removed_bytes`, `retired_transfer` and `replayed`. It is a local maintenance observation, not authenticated user attribution or native publication proof.

## Watcher retirement

The foreground watcher can explicitly opt into
[`--retire-completed`](RESUMABLE-TRANSFER.md#watch-a-remote-branch).
It uses the same guarded maintenance owner after native delta
import. A `RetireReceivedDelta` plan commits the exact transfer,
project, delta head and checksum, physical recipient replica, and
previous checkpoint. Collection is limited to chunks listed by
that transfer and unreferenced by every surviving manifest. Other
unreferenced chunks remain available for an explicit collection.

The watcher checks the recipient's exact received reference and
canonical receipt before starting removal. For recovery it requires
the same physical replica, retained receipt and deterministic
operation identity. A normal manual retirement or collection keeps
its existing explicit retry rules. The new action extends the
maintenance control encoding. Use a reader that recognizes the
action for a cache managed by this watcher.

## Resource limits

Transfer `Limits` continue to bound manifests, descriptor counts, chunk/assembly sizes, retained chunk bytes/entries, transfer counts and the cooperative operation deadline. Maintenance adds independent caps for the encoded control plan, removal file count/bytes, scanned content files, manifest reference edges and content verification work. These are logical bounds, not physical disk reservation or a process-wide memory/RSS ledger. Control-plan serialization and hashing have their own encoded-byte ceiling; stream buffers and allocator overhead are separate. The effective plan ceiling is also intersected with the transfer manifest-byte ceiling so ordinary receivers can bound reading the retained checkpoint. Fresh operations reserve conservative repeated-pass verification work; lower limits on a retry remain enforced even when some planned files are already absent.

| CLI option | Default | Purpose |
|---|---:|---|
| `--max-maintenance-plan-bytes` | 16 MiB | Retained control checkpoint |
| `--max-removed-files` | 100,000 | Planned removed files |
| `--max-removed-bytes` | 512 MiB | Planned removed file bytes |
| `--max-scanned-files` | 200,000 | Bounded content validation work |
| `--max-reference-edges` | 1,000,000 | Retained manifest descriptors |
| `--max-hash-bytes` | 2 GiB | Content file verification work |

For N guarded content files and E manifest descriptors, fresh planning conservatively reserves three N file visits and two E reference visits. Content-byte reservation covers four passes over manifest bytes, three over assembly bytes and two over cached chunk bytes. These bounds include the initial proof and validation before removal. A pending retry charges actual remaining guarded-file hashing plus retained-manifest reads against one content-byte counter, while retaining the conservative original inventory/count caps. Control JSON remains separately bounded by the plan ceiling.

The plan retains file guards so large inventories may hit the plan limit before cache entry limits. Choose caps explicitly for the intended cache size. A limit refusal during initial preflight precedes deletion. A lower cap on a later retry can refuse continuation, retaining the pending plan and existing progress. No project history is pruned to satisfy these cache limits.

See [implementation status](IMPLEMENTATION.md) for integrated executed checks and the distinction between process-exit fixtures and physical power loss.

## Read-only operational discovery

Use [cache listing and maintenance observations](TRANSFER-CACHE-DISCOVERY.md) to inspect existing transfers or recover the exact context of a retained plan without initializing, resuming or repairing cache state.
