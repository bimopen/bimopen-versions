<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Structured workflow commands

`bimv workflow` runs W-01 on a local repository containing
contract-managed structured model revisions. The adapter or host supplies
the exact declaration, record identities and initial model revisions
through the [adapter contract](ADAPTER-CONTRACT.md). The existing
`bimopen import` command continues to create its legacy projection, with
the corresponding `bimopen integrate` and `bimopen rebase` commands.

The [supervised editor protocol](EDITOR-STDIO.md#integrate-a-revision)
uses the same Integration workspace when the editor already owns the
repository. It computes the unique common merge base between the active
branch and an exact received revision or another working branch tip.

## Start a workspace

To supply a plan from a host, encode its Inputs and Context using
`bimv_core::workflow::encode`. Context includes the exact project,
operation, declaration, branch roles and SHA-256 of the complete encoded
Inputs. Inputs identifies either the Integration endpoints or the
oldest-first LinearReplay range and destination.

```sh
bimv workflow start project --context context.gbwf --inputs inputs.gbwf \
  --transaction "$START_TX"
```

The host files are canonical GBWF records. The input reader accepts
regular non-symlink files with limits of 1 KiB for Context and 160 KiB
for Inputs. Integration needs explicit local DAG capability. LinearReplay
also needs explicit reference-event capability. Keep the returned
`genesis` and `checkpoint`. They are equal after a fresh start.

### Start an integration from branch tips

```sh
bimv workflow start-integration project --target main --target-tip "$OURS" \
  --source topic --source-tip "$THEIRS" \
  --operation "$OPERATION_ID" --transaction "$START_TX"
```

BIMopen Versions uses the two exact revisions to find one common merge base in
their all-parent history. If multiple bases are available, the error shows
up to eight candidates. Pass `--base REVISION` to select an exact common
ancestor. The selected base
must be reachable from both tips and have the same adapter declaration.
Identical tips and unrelated histories are refused. The command checks both
branch tips before creating the workspace at
`workflow/integration/OPERATION_ID`. It returns the selected base,
workspace branch, genesis, checkpoint and receipt. Model branches
keep their existing tips until an explicit finish updates the target.

List the full candidate set in pages with
`bimv merge-bases project "$OURS" "$THEIRS"`. Keep the same revisions
and pass a returned `next_after` as `--after` to continue.

Keep the original command arguments for an exact retry. The start
receipt is retained after either branch moves and after backup and
restore. Use `workflow conflicts` to inspect the conflicts before
recording choices and finishing the integration.

### Start a replay from revisions

`start-replay` builds the same structured plan from explicit local
selections. It takes the commits after the excluded boundary up to
the original source tip, in oldest-first order.

```sh
bimv workflow start-replay project --source topic --source-tip "$ORIGINAL_TIP" \
  --boundary "$BOUNDARY" --onto "$DESTINATION" --onto-branch main \
  --operation "$OPERATION_ID" --transaction "$START_TX"
```

The source range must contain 1 through 4,096 linear revisions.
The excluded boundary may itself be a merge revision. Use
`--onto-branch` to guard the named destination branch at the selected
revision. Omit it to pin the destination by revision alone.

The operation ID determines three fresh refs under
`workflow/replay/`, `workflow/candidate/` and `workflow/archive/`.
The result gives their names, the number of source revisions and the
genesis and checkpoint for subsequent commands. Creation is atomic.
The archive points to the original tip. The source branch moves only
when the completed replay is explicitly published.

Keep the original command arguments for an exact retry. BIMopen Versions derives
the plan from the same immutable IDs and returns the original start
receipt, including after the source advances. Hosts can still supply
canonical files with `workflow start` to use their own branch names.

## List workspaces

```sh
bimv workflow list project --limit 16
bimv workflow list project --pending --limit 16
bimv workflow list project --after "$CURSOR" --limit 16
bimv workflow list project --include-custom --limit 16
bimv workflow list project --include-custom --after "$CURSOR" --limit 16
```

By default, this read-only command lists only canonical workspaces created
by `start-integration` and `start-replay`, using
`workflow/integration/<operation-id>` and `workflow/replay/<operation-id>`
refs with canonical operation IDs. A generic `workflow start` may use
caller-selected role names and is not included by default. Other refs
under `workflow/`, including custom refs, editor refs, candidates and
archives, are skipped as entries. A custom ref that happens to use an
Integration or Replay prefix is still skipped unless its suffix is an exact
canonical operation ID.

Pass `--include-custom` to scan all live refs in bounded pages. BIMopen Versions probes
the reserved W-01 context row, verifies that its recorded workspace role
matches the ref, and audits valid matches with the typed reader. This also
finds host-named workspaces outside `workflow/`; ordinary model branches and
non-revision refs are skipped. The response scope changes to
`all-w01-workspaces`. Keep the flag on every page request because it also
changes the cursor's range and meaning.

Use `--pending` to rediscover work after restarting. It shows active
integrations and active or ready replays. A ready replay still requires
explicit publication. Terminal workspaces remain available in the
unfiltered list and through exact checkpoint inspection. The filter
does not change the scan budget or cursor order.

The limit counts every ref scanned under the selected range, so skipped refs
still advance the cursor. BIMopen Versions may inspect one additional ref as a bounded
lookahead to determine whether another page exists. A page may contain no
workspaces and still return `next_after`; continue until it is `null`. Returned
entries include exact genesis and current checkpoint, kind, phase and
branch roles. BIMopen Versions audits each entry against one pinned repository view.
A malformed canonical target or invalid workspace fails the listing
closed. Listing does not mutate repository state.

## Inspect and resolve

```sh
bimv workflow status project --genesis "$GENESIS" --checkpoint "$CHECKPOINT"
bimv workflow conflicts project --genesis "$GENESIS" --checkpoint "$CHECKPOINT"
```

Status identifies the exact branches, declaration, state and step.
Conflicts reports exact counts and bounded samples in projected record
order, with `choice_recorded` for each sample. `--limit` accepts 0–100
and defaults to 20. A limit of zero returns counts only. Copy the
namespace and key as hexadecimal from the result. The alternatives
name stored record commitments when present. Use `--offset 0` to
include projected element IDs and `next_offset` for paging. Continue
on the same checkpoint until the offset is null. Conflict listing
reports `verification_scope: "affected-records"`.

To inspect exact alternatives for one conflict, use the same checkpoint
and address returned by the listing:

```sh
bimv workflow conflict-values project --genesis "$GENESIS" --checkpoint "$CHECKPOINT" \
  --namespace-hex "$NAMESPACE" --key-hex "$KEY"
```

This checks only the selected conflict's record at the three pinned
model endpoints after auditing the workspace. It reports absent
alternatives as null and includes the byte length and exact hex value
for present alternatives up to 64 KiB each. Larger values report
their byte length and `value_omitted: true`. The output is raw adapter
payload data. The command records no choice and performs no semantic
validation. To inspect a larger alternative, add
`--export-side base|ours|theirs --output PATH`. The command verifies
the same pinned conflict before publishing the chosen raw bytes to a
new file. It refuses an absent alternative or an existing destination
and reports the exported byte count and raw payload SHA-256.

```sh
bimv workflow resolve project --genesis "$GENESIS" --checkpoint "$CHECKPOINT" \
  --namespace-hex "$NAMESPACE" --key-hex "$KEY" --take theirs \
  --transaction "$CHOICE_TX"
```

The `--take` alternatives are `base`, `ours`, `theirs` and `delete`.
Use `--edited-file` for an explicit replacement with raw record bytes.
The input ceiling is 1 MiB and the core admits the encoded envelope
against its writer bounds. An empty file selects a present empty
record. A new choice or replacement uses a new transaction ID and
the current checkpoint. Keep its returned checkpoint for the next
operation. Saving a choice verifies its exact conflict at the three
model endpoints and advances only the workspace. The saved choice
can be retried with its original predecessor and transaction.

### Preview the current result

```sh
bimv workflow preview project --genesis "$GENESIS" --checkpoint "$CHECKPOINT" --limit 20
```

Preview works on an active Integration or LinearReplay step. Counts
cover every affected record and distinguish additions, modifications,
removals, unchanged records and unresolved conflicts relative to the
working side of that step. Each page shows the original alternatives,
the projected result BLOB identity and whether the outcome is automatic,
resolved by a retained choice or unresolved. An edited choice can
predict a BLOB identity before that BLOB is stored. For an unresolved
row, the absent predicted identity leaves the outcome open.

Use `--offset` with the returned `next_offset` and the same checkpoint.
The limit ranges from 0 through 100. Zero returns counts without rows.
Preview reads the selected checkpoint without writing the model or
workspace. The result reports `verification_scope: "affected-records"`.
BIMopen Versions verifies the workspace and declarations, checks both delta paths,
and reads all alternatives for affected records. It skips identical
subtrees. Conflict listing uses the same checked affected-record walk.
Finishing opens complete models, prepares the complete candidate and
checks the live branch and workspace guards. Semantic validation remains
explicitly absent.

### Inspect an older workspace

The same `workflow status` command can inspect retained BIMopen
integration profiles 1–4 and native replay profiles 1–2.

```sh
bimv workflow status project --checkpoint "$CHECKPOINT"
bimv workflow status project --workspace-branch "$ORIGINAL_WORKSPACE" \
  --checkpoint "$CHECKPOINT"
bimv workflow status project --genesis "$REPLAY_GENESIS" --checkpoint "$CHECKPOINT"
```

A W-01 checkpoint alone is sufficient for status, conflict listing,
preview, resolution, completion, replay, publication and cancellation.
The reader discovers its genesis through bounded parent traversal and
then audits the typed history. Write commands still check their exact
preconditions. Supply the genesis explicitly to skip this discovery and
avoid an additional audit on commands that repeat it before publishing.
Native legacy replay also discovers its genesis from a checkpoint, using
the same audit budget for discovery and history verification. An explicit
genesis skips the discovery walk. For legacy integration, the checkpoint
can supply the original workspace name. Pass `--workspace-branch` to check a name explicitly. Both routes run
the original typed reader and verify the binding and history. For a
genesis-based lookup, BIMopen Versions checks
the two reserved format keys in the exact genesis and dispatches to the
corresponding typed reader. Missing or competing format keys are refused.
The native reader selects its integration or replay profile from the
committed records. The selected checkpoint can precede the current
workspace head.

The result shares the operation kind, phase, workspace branch and
checkpoint fields with structured status. Legacy results identify
`history_format` and `history_profile`, and expose the original native
plan commitment and completion details. They omit the structured
schema version and declaration. A legacy replay's active step reports
its current choice count and, when present, the decision's original
introduction predecessor. Terminal replay steps return a null current
choice count. Edited payloads stay out of the status response.

Every status response also includes an additive `workflow_summary` for
presentation across these formats. It reports `summary_version`, `format`,
`schema_version`, `adapter_profile`, `kind`, `phase`, `checkpoint`,
`workspace_branch` and `model_branch`. W-01 uses `format: "bimv-w01"` with
the core schema version and no adapter profile. Historical BIMopen
integrations and replays keep their `bimopen-integration` or
`bimopen-replay` tag and original adapter profile; their schema version is
null. Existing detailed status fields and typed historical readers remain
unchanged. This read-only summary is presentation data, not a workflow
record, validation result, preparation input or publication evidence.

Status uses the existing typed readers and their audit limits. Legacy
integration limits are listed under `workflow status --help`. The
original commands still handle legacy writes and payload inspection.

## Finish, publish or cancel

For a LinearReplay with several source revisions, `replay-run` drives the
remaining steps in order using explicit transaction IDs. Supply one model ID
and one workspace ID per remaining source revision, oldest first:

```sh
bimv workflow replay-run project --genesis "$GENESIS" --checkpoint "$CHECKPOINT" \
  --model-transaction "$MODEL_TX_1" --workspace-transaction "$WORKSPACE_TX_1" \
  --model-transaction "$MODEL_TX_2" --workspace-transaction "$WORKSPACE_TX_2" \
  --message "Replay structural changes" --allow-unvalidated
```

The command stops at the first step it cannot complete and returns
`outcome: "stopped"`, the last checkpoint, completed/applied/skipped counts,
and `transaction_pair_offset`. Inspect and resolve any reported conflict at
that checkpoint, then run `replay-run` again with only the transaction pairs
from that offset onward. Reuse the same pair for a step that did not complete.
If `requires_reinspection` is true while the checkpoint is confirmed, retry
from that checkpoint with the same pair IDs at the reported offset; retained
receipts let BIMopen Versions acknowledge a step that committed before its response was
lost. If `checkpoint_confirmed` is false, use `workflow list` and `workflow
status` to audit the current checkpoint before calculating the remaining pair
list; do not rely on the returned offset until then. When all steps finish,
the result is `outcome: "ready"`; run `workflow publish` separately. The
command never moves the source branch itself.

```sh
bimv workflow finish project --genesis "$GENESIS" --checkpoint "$CHECKPOINT" \
  --model-transaction "$MODEL_TX" --workspace-transaction "$FINISH_TX" \
  --message "Resolve structured records" --allow-unvalidated
```

Integration writes the model with both parents and finalizes the
workspace. LinearReplay advances one step and reports `applied` or
`skipped`. An empty Skip leaves the mapped revision and has a null
model receipt. When replay reaches Ready, publish explicitly.

```sh
bimv workflow publish project --genesis "$GENESIS" --checkpoint "$READY" \
  --event-transaction "$EVENT_TX" --workspace-transaction "$PUBLISH_TX" \
  --allow-unvalidated
bimv workflow cancel project --genesis "$GENESIS" --checkpoint "$ACTIVE_OR_READY" \
  --transaction "$CANCEL_TX"
```

Publication moves the replay source to the mapped tip and preserves
the original archive. Cancellation closes Active Integration or
Active/Ready LinearReplay and preserves model refs. Each mutating
command returns its workspace receipt and resulting checkpoint.
Use the exact original command inputs, predecessor and transaction
IDs for a retry after a lost response. Retained success preserves
later heads. An exact Integration retry reconstructs the request from
the affected records and verifies both retained receipts. If the
affected-record walk reaches a work limit, the command can continue
through complete model verification within the operation's remaining
budget. Fresh Integration and LinearReplay step completion open
complete models.
The JSON results describe local draft outcomes and report
`semantically_validated: false`, `verified_user_identity: false` and
`shared_admission: false`.

Each command has an independent bounded native audit and cumulative
adapter context. Fresh finalization verifies the three selected immutable
models in one pinned read. A bounded cache reuses verified shared
subtrees within that read and charges each model's logical records and
bytes. Fresh model completion still verifies its complete model closure.
Use `--help` for limits. Separate invocations re-audit the selected
workspace prefix. The [pre-optimization synthetic Integration benchmark](BENCHMARKS.md#structured-workflow-cli-integration-2026-11-09)
records single observations from 100k to 10M records with explicit limits.
The baseline default conflict listing reached its work ceiling at
each measured size. In the later
[paired comparison](BENCHMARKS.md#shared-structured-workflow-opening-2026-11-09),
the optimized default accepted the 100k fixture. At 500k and above
both builds reached the adapter work ceiling with default limits.
