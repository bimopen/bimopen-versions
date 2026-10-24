# Experimental portable reference-event framing

<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

`gitb_core::ref_event` defines strict canonical bytes for a purpose-specific reference-publication request and event. The module is portable and does not open a repository. This framing is used by [controlled local rebase](CONTROLLED-REBASE.md); the portable module itself supplies no native reference writer, stored event table, capability-family-v6 migration or rebase command. Existing model revision/request/archive encodings remain unchanged.

The public types are `RefState`, `RefGuard`, `RefOnto`, `RefUpdateRequest` and `RefUpdateEvent`, with a separate `RebaseOperationId`. Constructed or deserialized values are input data. Successful `validate`, `canonical_bytes`, `decode`, `commitment` or `id` calls do not prove ownership, checkpoint closure, native model validity, authorization, current heads or atomic publication.

## Canonical fields and identities

Integers use unsigned big-endian encoding; identifiers contain raw fixed bytes. Branch names follow the existing core ASCII branch-name rules and contain 1 through 128 bytes. A name is prefixed by its one-byte length. Completion messages are UTF-8 with an unsigned two-byte byte length and at most 4,096 bytes.

`RefUpdateRequest` uses the following field order:

```text
"GBRU", u16 profile 1, u8 purpose 1 (RebasePublish),
project[16], transaction[16], operation[16],
source name, expected source state, replacement source state,
plan checkpoint[32], mapping checkpoint[32], ownership checkpoint[32],
selected-range commitment[32], archive name, archive head[32],
onto mode and revision[32], observed onto name only in mode 0,
candidate name, workspace name, completion transaction[16],
completion message, u8 guard count, ordered guards
```

Onto mode 0 is `ObservedHead { branch, revision }`; mode 1 is `PinnedRevision { revision }`. Pinned mode omits the branch entirely. A guard contains a name followed by its reference state.

| Reference state | Bytes | Meaning |
|---|---|---|
| `Absent` | tag 0 | No reference row |
| `PresentEmpty` | tag 1 | An existing row without a revision |
| `Present(id)` | tag 2, then 32-byte ID | An existing row with that revision |

These three states remain distinct. Unknown state/mode/purpose/profile tags, invalid names or UTF-8, truncated fields and trailing bytes are refused.

The maximum canonical request length is **10,258 bytes**. `RefUpdateEvent` is `"GBRE"`, unsigned two-byte profile 1, unsigned four-byte request length and the complete canonical request. Its maximum is **10,268 bytes**. The limit includes framing; JSON representations do not share these binary limits.

Identities use separate domains, each including its final NUL byte:

```text
request.commitment() = SHA256("gitb/ref-update-request/v1\0" || request bytes)
event.id()           = SHA256("gitb/ref-update-event/v1\0" || event bytes)
```

An event contains predetermined request input. It contains the completion transaction, but no completion revision ID. A future exact completion may refer to the event transaction and event ID without creating an event/completion hash cycle. The current codec neither derives nor verifies such a completion.

## Required shape and guards

This request purpose requires present expected and replacement source revisions. The archive head must equal the expected source revision. Source, archive, candidate and workspace names must be distinct; observed-onto mode also requires its branch to be distinct from all four. Equal old/new source IDs are permitted by framing and do not prove that a rebase changed topology.

There are at most 32 guards, strictly increasing by raw branch-name bytes and unique. The source name is forbidden in the guard array because its source precondition is already explicit. Encoding does not sort, deduplicate or repair invalid input.

Required guards must be present with exactly these values:

- Archive: `Present(archive_head)`.
- Candidate: `Present(replacement_source revision)`.
- Workspace: `Present(mapping_checkpoint)`.
- Observed onto, when selected: `Present(onto revision)`.

Additional distinct guards may use any of the three states within the same total count limit. Missing, contradictory, duplicate or out-of-order guards are refused. The event transaction must differ from its completion transaction.

Shape checks do not read the checkpoint objects or establish their project, history, ownership or mapping facts. For example, decoding two checkpoint IDs does not prove that either is a typed workspace genesis. Future native publication must independently validate those facts and evaluate fresh reference guards in its writer transaction. Exact retained retry semantics, reference-event/model transaction collisions and imported historical evidence also need their separate native contracts. No imported request is an instruction to move a local reference.

## Untrusted input and bounded decoding

`RefUpdateRequest::decode` checks the total binary limit, borrows names/message/fields, checks every field and exact end-of-input, and validates shape using a fixed 32-slot guard scratch array before creating owned input-derived strings or guard vectors. Event decoding bounds its outer frame and embedded request before applying the same request decoder. These are bounded framing/retention properties, not total process-memory or physical-I/O limits.

The types also implement Serde serialization/deserialization for data exchange and inspection. General JSON deserialization can allocate input-derived strings/vectors before canonical validation and is **not** the bounded binary decoder. Apply an external intake bound before such parsing, then validate the result; never treat a deserialized public value or diagnostic report as a private validation proof. `canonical_bytes` validates public values before producing canonical output.

## Executed portable evidence and remaining work

At this codec checkpoint, the focused portable suite passes 178 cases with no failures or ignores: the preceding 171 core cases plus seven independent reference-event vector tests. The new tests hand-frame bytes and fixed SHA-256 expectations independently of the implementation's writer/reader. They cover observed and pinned modes, all three guard states, exact maximum widths and Unicode messages, field and commitment changes, invalid required guards/roles, every truncation of the fixture, unknown tags/lengths/UTF-8, trailing data and public JSON inputs that still fail canonical validation.

Local formatting, strict workspace all-target lint, portable core/adapter all-target lint, portable core/adapter WebAssembly compilation, Windows GNU workspace all-target strict lint and Android ARM64 workspace compilation also pass for this addition. Cross-compilation does not establish target-runtime behavior. No hosted CI or native-vault mutation was run for this slice.

This evidence qualifies the tested portable codec slice. The later [typed rebase data module](REBASE-DATA-CODEC.md) derives a pure exact completion template. The [retained workspace inspector](REBASE-WORKSPACE-INSPECTION.md) additionally verifies generic Active/Ready history. The later [retained-event foundation](RETAINED-REFERENCE-EVENTS.md) adds private purpose-aware stored-event/Published completion auditing and transfer handlers, which was initially gated. The subsequent [controlled local rebase](CONTROLLED-REBASE.md) adds operational generic writers/migration and public lifecycle qualification. Native semantic replay, signed reapplication and broader controlled-rebase modes remain unfinished. The broader [implementation scope](IMPLEMENTATION.md) and [open requirements](OPEN-QUESTIONS.md) remain authoritative. No new performance or native-format qualification is implied.
