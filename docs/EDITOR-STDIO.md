<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Supervised local editor protocol

An editor can launch `gitb serve-stdio` once for a protected LocalDraft
repository. The child holds the repository lock until it exits and serves
requests sequentially. Repeated reads reuse the open repository. After one
complete edit baseline scan, subsequent batches check and update only the
affected records and tree paths through the native adapter session.

```sh
gitb serve-stdio PROJECT_DIRECTORY --project PROJECT_ID --edit-branch main
```

The parent starts the executable with piped standard input and output and
supplies the expected project ID from its own configuration. It can omit
`--edit-branch` for a read session. Only that existing branch accepts editor
batches. The `received`, `exchange`, `review`, `workflow`, and `rebase` branch
namespaces are reserved. The command uses inherited streams and the local
account's repository permissions. Keep both pipes private to the supervising
process. There is no socket or listener. Other commands that need an open
native repository may return `storage_busy` while this child owns it.

## Framing

Each frame has a four-byte unsigned big-endian byte count followed by one
UTF-8 JSON object. The body must occupy 1 to 8,388,608 bytes. Standard output
contains only frames, while startup and terminal diagnostics go to standard
error. Each write flushes its response. Wait for the greeting before sending a
request and read a response before sending the next. A parent that captures
standard error should drain it independently.

The first frame reports `version: 1`, `event: "ready"`, `project`, `replica`
(the physical replica ID), `edit_branch`, `limits`, and
`shared_admission: false`. Compare both project and replica to the expected
identity when reconnecting after an interrupted edit.

```json
{"version":1,"id":1,"request":{"op":"head","branch":"main"}}
```

IDs are positive, strictly increasing unsigned 64-bit integers in a
connection. Use small consecutive integers for compatibility with clients
that represent numbers as binary64. Content IDs have 64 lowercase hexadecimal
digits. Project, replica, element and transaction IDs have 32. Byte arrays
contain integers from 0 through 255.

Replies contain `version`, the same `id`, and `ok`. Success includes
`result`. Failure includes `code`, `error` (a bounded diagnostic for humans),
and `terminal`. Branch preconditions, transaction reuse and work limits are
reported as `head_changed`, `precondition`, `transaction_reused`, and `limit`.
Terminal storage or integrity failures close the connection after reporting
their code if the pipe is still available. Treat `storage_uncertain` as a
recovery condition before continuing. An invalid frame, unknown field,
unsupported version or repeated ID terminates the process with a nonzero
status. Clean EOF between requests closes the child without publishing any
prepared batch. `shutdown` also returns an empty result before exiting.

## Read and compare

| Operation | Request fields besides `op` | Result |
| --- | --- | --- |
| `head` | `branch` | `head`, null if the existing branch is empty. |
| `read_value` | `revision`, `element` | `value`, the exact stored record bytes as an array, or null if absent. |
| `compare` | `before`, `after` | `report` and an ordered `changes` array with `element`, `before` and `after` blob IDs. |

For a generic adapter record, the element ID is the canonical address
projection, and the returned bytes are the generic adapter envelope. Rust
hosts can use `gitb_core::adapter::codec` to derive IDs and decode records.
The comparison skips equal subtrees and uses blob IDs without loading
payloads. The value limit is 1 MiB. A comparison can report up to 4,096 changes
within a budget of 100,000 node reads, 16 MiB of encoded node reads, 2,048
pending tasks and 400,000 work units. A limit failure returns an error with no
partial result. Use the native library for larger comparisons.

## Save and recover

1. Call `open_edit` with the current branch `revision`. The result contains
   `session` with `revision`, `declaration`, `records`, and `record_bytes`.
   The baseline must use the generic adapter projection with exact-record
   reconstruction and declared incremental batch support. The parent is
   responsible for obtaining the batch from the matching host adapter.
2. Call `prepare_edit` with a `batch` object containing `base`,
   `declaration`, `transaction`, `message`, and `changes`. Each change
   contains byte arrays `namespace` and `key`, an explicit `expected_blob`
   (null for absence), and an explicit `value` (null deletes, an empty array
   preserves a present empty payload). Blob IDs bind the projected envelope.
   Persist the exact batch and transaction in the parent if it must recover a
   receipt after a restart. The result includes a token equal to this request
   ID. Preparing checks the preconditions and stages one batch in memory.
3. Call `commit_edit` with the `token`. The result contains a durable native
   `receipt`, the advancing `session`, and `semantically_validated: false`.
   If the connection survives, the parent can retry with the same token and a
   new request ID. The original revision is returned with `replayed: true`.
4. Call `discard_edit` with the exact token to release the in-memory slot.
   Discard never reverses a committed revision. After discarding, send the
   next batch against the advancing revision or use `close_edit` to drop the
   baseline. Both methods return an empty result.

For a lost acknowledgement after a child exits, open a new connection to the
same physical replica and edit branch and call `recover_edit` with the exact
original `batch`. This verifies the historical baseline and, when present,
the exact retained transaction and revision. A successful result contains
`receipt` (null for an exact lookup with no receipt) and
`semantically_validated: false`. It never publishes a new edit or moves the
branch. On a verified miss, inspect the current branch and prepare a fresh
attempt only when its guards still match. If recovery refuses because storage
requires attention, use the [storage recovery procedure](MODEL-HISTORY-DURABILITY.md)
before attempting another write.

Complete baseline verification uses separate limits for record count
(`--baseline-records`, one million), logical record data
(`--baseline-bytes`, 512 MiB), encoded input (`--baseline-input-bytes`, 1 GiB),
work (`--baseline-work`, two billion units) and duration
(`--baseline-seconds`, 30 seconds). Per-request edits and reconstruction of
the original batch during receipt lookup use separate native adapter budgets.
The one prepared slot has a 16 MiB logical retained-buffer limit. These limits
exclude native cache memory. Protocol requests run
synchronously and a disconnected pipe does not cancel an already accepted
commit. Keep the editor's UI responsive by driving the pipe from a background
task.

The receipt records a local unattributed draft. Host semantic validation,
user signatures, multi-client authentication, watcher delegation and shared
admission are separate contracts. The child currently requires an already
initialized generic incremental projection. The native editor change feed
and its user interface are still pending.
