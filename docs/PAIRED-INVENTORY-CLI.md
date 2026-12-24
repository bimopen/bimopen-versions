# Local paired inventory comparison CLI

SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
SPDX-License-Identifier: AGPL-3.0-or-later

`bimv exchange diff SOURCE TARGET` compares two actual complete local native repositories as bounded, redacted metadata observations. It does not merge, delete, admit history, move references or authenticate a user.

```sh
bimv exchange diff ./source-replica ./target-replica \
  --max-output-rows 200 --max-output-bytes 1048576 \
  --page-rows 128 --max-pages 1000
```

## Native opening and compatibility

Each cold invocation opens both repositories using their existing ownership, storage-health, format and project checks. It captures two fully verified complete native inventory pins, then requires successful construction of the actual paired difference owner. The project and exact captured LocalDraft profile must match. Different protected replica labels are permitted. Unknown, incompatible, damaged or busy repositories are refused. Canonically identical repository/database paths are rejected before native opening; Unix hard-link aliases are also rejected by device/inode identity. Native exclusive ownership remains in force on all platforms; the command never reuses one handle to bypass two-repository locking.

Full initial native verification, metadata preflight and complete commitment scans occur on both sides. Small output limits do not make cold opening or full verification incremental. Complete initial costs remain even if the result is empty or truncated. The command performs no model/history writer operation. Native backend opening and closing can change physical database bookkeeping; the logical read-only contract is unchanged complete backup content and protected witness evidence. It is not a claim of byte-identical physical database files across their whole open/close lifecycle.

## Redacted result

Successful output uses the normal `api_version`, `ok`, `result` envelope. `result.rows` contains only these metadata fields:

- `kind`: `source_only`, `target_only`, or `different`.
- `key_kind`: `object`, `reference`, `transaction`, or `ref_event`.
- `key_commitment`: project- and type-bound commitment of the native key.
- `source` and/or `target`: complete stored `value_bytes` and `value_commitment`.

Raw record contents, reference names, transaction IDs, project/replica labels and local paths are absent. Key commitments hash the domain `bimv/cli/exchange-diff/key/v1` followed by a zero byte, project bytes, one native key-kind tag, big-endian 64-bit key byte length and native key bytes. Commitments are linkable observations; redaction does not establish anonymity, user identity or confidentiality for guessable data.

Target-only records are retained-history observations, not deletion candidates. A `different` transaction/event row reports divergent records under the same native key; it is an explicit collision observation and confers no overwrite or merge authority. Matching object IDs are compared through the underlying actual-byte integrity check. The response explicitly sets `verified_user_identity: false`, `metadata_observations_only: true`, `merge_authority: false`, `target_only_deletion: false`, and `durable_resume: false`.

Runtime failures expose static stage messages while retaining native error causes internally, so storage quarantine/uncertainty codes remain available without printing path-bearing native details. Standard argument-parser diagnostics are unchanged.

## Completion and limits

`counts` describes only the rows actually returned: source-only, target-only and different. `complete: true` means comparison reached end-of-input; `truncated` is its exact inverse. `pages` counts successful page calls. `work` includes the paired owner's charged work, including conservative reservations in a final failed attempt. It is not an account of all initial native verification or process I/O.

A valid truncated prefix returns `ok: true`, `complete: false`, `truncated: true`. `stop_reason` is one of `output_rows`, `output_bytes`, `page_limit`, `comparison_limit` or `global_time_limit`. The complete case uses `complete`. A configured row limit may stop at an exact boundary before an additional page establishes EOF; this conservatively reports truncation. Equal prefixes may consume empty continuation pages. No cursor or token is printed: each new CLI invocation reopens, fully verifies and starts comparison again.

Failures before a genuine compatible pair exists remain errors, including initial verification, pre-pair timeout and a zero pair lifetime. Only a limit reached during later comparison can produce a truncated prefix. Integrity, ownership and storage-health errors remain errors; they are never relabelled as truncation.

| Flags | Default | Scope |
| --- | --- | --- |
| `--max-output-rows` | 1000 | Maximum returned metadata rows |
| `--max-output-bytes` | 1 MiB | Complete successful stdout JSON, including outer envelope and final newline |
| `--max-pages` | 10000 | Successful comparison pages per invocation |
| `--page-rows`, `--page-bytes` | 128, 256 KiB | Pair output rows and logical descriptor bytes per page |
| `--page-scan-rows`, `--page-scan-bytes` | 8192, 128 MiB | Pair scan work per page |
| `--pair-max-work-rows`, `--pair-max-work-bytes` | 100 million, 64 GiB | Cumulative pair work |
| `--pair-max-seconds` | 600 | Pair lifetime, narrowed by the overall remainder |
| `--source-max-rows`, `--target-max-rows` | 12.5 million each | Complete inventory row counts |
| `--source-max-descriptor-bytes`, `--target-max-descriptor-bytes` | 1 GiB each | Complete logical inventory descriptor metadata |
| `--source-max-work-rows`, `--target-max-work-rows` | 50 million each | Independent native inventory work, including commitment scan |
| `--source-max-work-bytes`, `--target-max-work-bytes` | 32 GiB each | Independent native inventory full-value work |
| `--source-max-seconds`, `--target-max-seconds` | 600 each | Independent captured pin ages, narrowed by the overall remainder |

The existing native maintenance flags apply independently to each repository: object/branch/transaction counts, decoded object/resource/descriptor bytes, native scratch, aggregate bytes, revision edges, shape work and complete typed event audit limits. For example, common `--max-descriptor-bytes` is the native decoded-resource limit; `--source-max-descriptor-bytes` is the complete inventory descriptor metadata limit. Neither substitutes for the other.

Common `--max-seconds` (default600) is also the overall cooperative invocation clock. Remaining time narrows each native maintenance pass, typed event audit, pin age and pair lifetime; nested stages do not receive fresh full allowances. Native maintenance and typed-audit allowances each deduct the original invocation elapsed time before source and target inventory capture. An exhausted typed allowance remains zero, preserving legacy profiles that perform no typed audit while refusing a required audit. Existing native `Repository::open`, filesystem calls, serialization/output and native close bookkeeping cannot be forcibly preempted by this command. Checks before/after openings, during comparison and after result serialization account elapsed time without claiming a hard wall-clock interrupt. Expiry observed after serialization relabels the bounded result as an incomplete `global_time_limit` prefix and refits that diagnostic under the stdout cap; this fixed fallback does not restart comparison or claim to preempt final output.

Output admission reserves a conservative fixed footer and counts each redacted row's exact serialized bytes, avoiding repeated whole-prefix serialization. A final exact envelope/newline check enforces the successful stdout cap. Conservative reservation can return fewer rows than an ideally packed prefix; maximal packing is not promised. The cap does not bound help or error diagnostics, allocator overhead, database caches or total RSS. Native page and per-side/pair work limits remain independently enforced.

See [paired inventory API](PAIRED-REPLICA-INVENTORY.md) for per-row ordered-seek costs, matching-object extra point reads, complete initial costs and pinned-page lifetimes. This CLI is not sparse intake, durable distributed resume, network transport, semantic conflict resolution or authenticated publication.
