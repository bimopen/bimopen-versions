<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Opaque file history

The opaque adapter versions a file as fixed-size byte chunks. A branch
holds one artifact and shares its history with branches created from its
revisions. Use the ordinary `head`, `branch`, `revision` and `backup`
commands to work with that history.

## Save a version

Set `PROJECT`, `FIRST_TX` and `UPDATE_TX` to 32-digit hexadecimal
identifiers. Use a different transaction ID for each new save.

```sh
gitb init repository --project "$PROJECT"
gitb opaque save repository artifact.bin --transaction "$FIRST_TX"
```

The first save requires an empty branch. The default branch is `main`.
Use the returned receipt revision as the expected head for the next save.

```sh
gitb opaque save repository artifact.bin --transaction "$UPDATE_TX" \
  --expected-head "$BEFORE"
```

An update stores the changed chunks and the new file manifest in one
commit. An identical file creates no revision. A new save with a stale
head fails before publication. To retry after a lost response, pass the
same file bytes, original expected head, transaction ID and message.
An exact retry returns the original receipt and preserves any later
branch head. Each input file may contain up to 15 MiB, including an
empty file. The command reads a regular file and verifies the complete
prior artifact before preparing an update.

## Compare and restore

```sh
gitb opaque diff repository "$BEFORE" "$AFTER" --limit 20
gitb opaque export repository "$AFTER" restored.bin
```

The comparison verifies both complete artifacts and reports their sizes,
SHA-256 digests, the total number of changed 256 KiB blocks and a sample
of their offsets. `--limit 0` returns the count without block samples.
Block positions describe bytes only. The opaque adapter provides no
object identity or semantic merge.

Export verifies chunk lengths, positions and the complete file digest
before publishing the output. It creates a new file and refuses an
existing destination. These commands use local draft attribution and
the project's ordinary repository and operation limits.
