<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Resumable artifact transfer

The native `bimv-exchange::transfer` API retains complete chunks of a canonical exchange bundle, portable model delta, reference-event artifact, project inventory pack or revision scene set in a private local cache. Separate processes can reopen that cache and request the remaining chunks. The CLI provides the same artifact workflow under `bimv exchange transfer`.

The private cache supports local artifacts and authenticated SSH sessions. The [offline exchange contract](OFFLINE-EXCHANGE.md) governs history union and catalog publication. User identity, peer enrollment and shared admission follow separate contracts.

## Immutable transfer identity

A `Manifest` commits to the project, exchange and backup profiles, complete bundle checksum, backup snapshot, total byte length and every ordered chunk descriptor. Its identity is the SHA-256 content ID of its canonical `GBTMAN01` encoding. Public manifests and reports are data, never private native admission proofs.

The encoding has a 106-byte header followed by fixed 82-byte descriptors. Header fields are magic, project, exchange profile, backup profile, bundle checksum, backup snapshot, total bytes and descriptor count. A descriptor contains kind, offset, length, chunk hash, object-presence flag and a fixed object-ID slot; an absent object slot is zero. Integers use big-endian framing. Unknown profiles, kinds, flags, inconsistent coverage and trailing bytes are refused.

Supported profile pairs are:

| Exchange envelope | Backup payload | Base role |
|---|---|---|
| 1 | 1 | LocalDraft |
| 2 | 5 | LocalDraft with merge DAG capability |
| 3 | 6 | LocalDraft with retained reference-event capability |

Existing exchange and backup bytes are unchanged. Signed-authority roles remain unsupported by exchange; transfer does not convert them or upgrade a destination. A source capability requires an explicitly compatible destination, including when the particular advertised heads use only older revision forms.

Chunks cover the entire bundle exactly once, without gaps or overlap: one prefix, complete object rows, reference rows, transaction rows, reference-event rows when present, and one trailer. These are archive-row boundaries, not fixed-size network packets. An object row includes its object ID and framing. Large rows must fit the configured chunk limit; there is no partial-row checkpoint or automatic subdivision.

`build_manifest(bundle, staging, limits, exchange_limits)` performs complete native bundle staging and verification, then independently binds the row inventory to the verified bytes. A manifest obtained elsewhere is not a substitute for the final native verification.

### Multi-file inventory packs

Export from an inventory repository at an exact shared base. The following
commands use a pack containing all revisions required through HEAD.

```sh
bimv inventory-pack export SOURCE PACK --base BASE --head HEAD --range
bimv exchange transfer prepare-inventory PACK MANIFEST --project PROJECT --base BASE --head HEAD
```

Preparation verifies frame hashes and commits to the supplied project,
ordered endpoints and fixed blocks. Verify the returned transfer ID and
endpoints through a trusted channel. Configure the read-only SSH subsystem
to run `bimv exchange transfer serve PACK MANIFEST` with fixed server paths.
On the destination, repeat the fetch until the transport is complete.

```sh
bimv exchange transfer fetch-ssh HOST CACHE --expected-manifest ID
bimv exchange transfer receive-inventory LOCAL CACHE ID --base BASE --head HEAD
```

For removable media, substitute
`bimv exchange transfer receive CACHE PACK MANIFEST --expected-manifest ID`
for the fetch. The default transfer ceiling is 64 MiB with at most 80,000
inventory frames. The inventory CLI also caps packs at 256 MiB and 100,000
frames. The receiving repository must already hold BASE. Intake checks
the project, endpoints, cached blocks, ancestry, objects and transaction
receipts before retaining HEAD under `received/closure/HEAD`. It leaves
the working branch in place. SSH authentication does not certify authorship
or authorize shared publication.

### Follow a published inventory branch over SSH

Configure a dedicated SSH subsystem named `bimv-inventory` with the equivalent
of this command, using administrator-selected absolute paths and identifiers.

```sh
bimv exchange transfer serve-inventory SOURCE --project PROJECT --branch main
```

Only expose a branch to accounts permitted to read its entire ancestry,
including merged histories and deleted documents. The client cannot choose
the source directory or branch. Use a trusted SSH host alias with a known
host key and a public key accepted by the server.

```sh
bimv exchange transfer watch-inventory-ssh HOST LOCAL CACHE --project PROJECT --base BASE
```

Start at an inventory revision already retained locally and reachable
from the published tip. Each pass opens an SSH connection and emits one
JSON line. The eight-byte `BIMVIN01` request tag precedes a 16-byte project,
32-byte base and 32-byte pending head (zero selects the current tip).
The server replies with byte zero for an unchanged tip, or byte one,
a 32-byte selected head and a 32-byte manifest ID followed by the standard
transfer protocol. A resumed head must remain in the configured ancestry.
The server regenerates a temporary pack for each download attempt and
can leave a private temporary file if forcibly terminated during preparation.

- `partial` retains verified blocks. After a restart, use the reported
  `base` with `--resume-head HEAD --resume-transfer ID` to finish that
  exact selection, including when the published tip has advanced.
- `received` saves the verified revision on `received/closure/HEAD` and
  uses it as the next base. On restart supply this head as `--base`.
- `up_to_date` transfers no pack. The working branch never advances here.

Use `--attempts N` for bounded operation, `--interval-seconds N` to
change the default five-second interval and `--max-chunks-per-run N`
to bound each download. SSH interruptions back off for up to eight
consecutive failures by default. Local validation errors stop the watcher.
Retained transfers count against cache limits. This is a one-way draft
feed. It does not merge histories or confer shared write authority.

### Portable delta manifests

A delta has a separate manifest magic, `GBDTMAN1`. The 106-byte
header and 82-byte row layouts have the same widths as the archive
manifest. The profile pair is `(0, 1)` for linear history or
`(0, 2)` for DAG history. The archive snapshot slot instead contains
the selected head for a delta. The SHA-256 of the 89-byte prefix
commits to the base as well as the head, project and graph flag.
The only remaining descriptors are complete strictly ordered object
frames followed by the 33-byte terminator and checksum frame. The
existing archive manifest encoding and portable delta bytes retain
their original identities.

`build_delta_manifest` verifies the delta wire checksum and object
framing. The target still needs the complete declared base.
`Receiver::publish_delta` reconstructs the exact artifact, checks
its inventory against the retained manifest, and verifies the base
and head closures and exact difference in the native atomic
importer. A native caller can use `Receiver::prepare_delta` to do the
cache assembly and artifact checks before opening the destination. The
prepared file can outlive the receiver's cache lock. Explicit publication
rechecks the wire checksum and applies the same bounded native intake.
Preparation does not establish that the receiver has the required base. It retains a `received/closure/HEAD` reference. A retry
against the same received reference does not write another
checkpoint. Use ordinary archive import for catalog observations
and full-history intake.

### Reference-event manifests

Reference events use manifest magic `GBETMAN1` and the same
106-byte header and 82-byte descriptor widths. The profile pair
is `(0, 3)` for a complete event capsule and `(0, 4)` for either
thin event format. The archive snapshot slot contains the event
ID. The checksum slot contains the artifact's wire checksum.

The inventory covers the exact header, strictly ordered objects
and receipts, one event row and the checksum trailer. The
preparation pass checks canonical wire framing and bytes. The
native import separately verifies the selected dependency closure
and typed publication evidence. Existing event artifacts keep
their wire encodings.

### Revision scene set manifests

Scene sets use manifest magic `GBSCMAN1`, profile pair `(5, 0)` and
the same manifest header and descriptor widths. Both checksum fields
contain the SHA-256 of the original `scene-set.json` index. The
manifest identity commits to the project, index and each ordered
1 MiB block of the carrier. Only the final block can be shorter.
The ordinary archive, delta, event and replica formats are unchanged.

The carrier starts with `GBSCSET1`, an unsigned 32-bit big-endian
index length and the original index. Each entry contains the 32-byte
revision ID, one level byte (0 for detail and 1 for preview), an
unsigned 64-bit big-endian length and the original wrapped scene.
The wrapper starts with the existing scene checksum. Entries are
ordered by revision ID and level. The receiver checks the whole
index, the order, per-entry sizes and checksums, and the aggregate
scene-set digest. It derives filenames from the IDs and levels.

A spatial package uses `GBSCSET2` and the version-2 scene-set index.
The preview and detail entries keep their version-1 layout. After those
entries, each spatial set contains a 32-byte revision, a big-endian
unsigned 32-bit tile-index length, the original tile index and the raw
tile streams in ascending digest order. Each tile index binds its stream
lengths and digests. The receiver verifies the complete spatial inventory
and exact end of input. The manifest continues to pin the original index
and every transport block.

## Sender and receiver owners

Use one `Sender::open(bundle, manifest, limits)` for a batch of chunk reads. It owns one opened regular source file, validates the complete manifest once and caches its identity. `read_chunk(index)` then selects the descriptor directly, checks exact source length, reads and hashes the complete bounded range, and refuses changed bytes. Replacing the pathname does not replace the already opened file. Modification, growth or truncation of that opened file can cause refusal. Unread ranges are not freshly checked by each read.

The source path is checked before opening and the actual descriptor is checked afterward. Symlinks and nonregular files are refused. Source-path safety assumes trusted local directory ancestry; these portable checks do not establish a race-free boundary against a hostile same-account path mutator. The one-off free `read_chunk` convenience reconstructs a Sender for each call; repeated callers should retain the owner.

A `Receiver` exclusively owns its cache through a nonblocking operating-system file lock held for the owner's lifetime. A second cooperating owner receives a busy error. The lock file is retained, not removed to force entry. On Unix, cache directories and files require current-user ownership, exact modes 0700 and 0600 respectively, and regular files ordinarily require one hard link. Cache ancestors must satisfy the implemented ownership and replacement checks. Windows rejects reparse points; account-private ancestry and platform filesystem behavior remain part of the caller boundary.

| API | Behavior |
|---|---|
| `Receiver::open(cache, manifest, limits)` | Explicitly initialize or resume a transfer; may create private state and clean recognized interrupted temporaries. |
| `Receiver::open_existing(cache, id, limits)` | Inspect an existing exact transfer; creates, repairs and cleans nothing. |
| `Receiver::resume_existing(cache, id, limits)` | Explicit mutating resume of a known transfer after validating its retained manifest identity. |
| `missing()` | Rehash retained chunks and return absent indexes; corrupt existing chunks produce an error. |
| `missing_page(after, limit)` | Verify the same cache and count all missing chunks, retaining only the requested page. A zero limit counts without allocating an index vector. |
| `receive_chunk(index, bytes)` | Verify length and hash, reserve cache quota, synchronize and retain one complete chunk. An exact duplicate is rechecked and returns `false`. |
| `reconstruct()` | Rebuild or verify the exact assembled bundle; incomplete input is refused. |
| `verify(staging, exchange_limits)` | Reconstruct and perform complete native staging plus exact manifest-inventory comparison. |
| `publish(target, staging, request, exchange_limits)` | Verify, then invoke guarded native exchange import; returns both verification and import reports. |

A fresh assembly is read back and checked against the manifest before
no-clobber publication. A pre-existing assembly, including one found after a
publication collision, is verified before reuse. Local delta publication
reads the checked inventory and then rewinds the same open file for native
import.

Read-only inspection still takes the exclusive existing lock and performs bounded filesystem and hash work. It can refuse an interrupted publication window instead of repairing it. No status result is a certificate that the files cannot change later.

## Restart and interrupted files

Only a complete synchronized chunk is acknowledged. If a response is lost, retransmit that exact chunk: duplicate admission rehashes and synchronizes retained data. Reopening inventories the cache and verifies retained chunks; successful status does not depend on trusting an unverified byte-offset checkpoint.

Explicit initialization or mutating resume recognizes bounded `.chunk-HASH.partial`, `.manifest.partial` and `.assembled.partial` files. It can discard these unpublished temporaries and retry. On Unix it also recognizes the exact same-inode, two-link temporary/final pair possible during no-clobber publication; arbitrary external hard links are refused. A known-transfer resume validates the retained manifest identity before cleanup. Unknown files, unsafe permissions or unrecognized layout are refused rather than silently removed.

The cache does not automatically evict transfers or chunks. Use the explicit guarded [cache lifecycle API](TRANSFER-CACHE-LIFECYCLE.md) to retire a selected valid transfer or collect chunks proven unreferenced by every retained valid manifest. Filesystem calls are cooperative deadline boundaries, not preemptible operations. File synchronization and Unix directory synchronization are used, but this API does not claim a portable power-loss guarantee on every filesystem or platform. An error can occur after a cache file became durable; inspect or resume the exact transfer instead of assuming nothing was retained.

## CLI sequence

Uppercase arguments below are caller-supplied paths or full returned IDs, not literal values. Keep the exact bundle, manifest ID, bundle checksum, expected catalog head and transaction ID before submission. Export remains a complete-history operation:

```sh
bimv exchange export SOURCE BUNDLE --staging-directory STAGING
bimv exchange transfer prepare BUNDLE MANIFEST --staging-directory STAGING
```

`prepare` creates a new manifest without overwriting an existing output. Preserve its returned `transfer_id` and `bundle_checksum`. Receive a bounded amount in each invocation, then repeat with the same inputs:

```sh
bimv exchange transfer receive CACHE BUNDLE MANIFEST --expected-manifest TRANSFER_ID --max-chunks-per-run 100
bimv exchange transfer status CACHE TRANSFER_ID --sample-limit 100
bimv exchange transfer missing CACHE TRANSFER_ID --limit 100
```

`missing` returns `next` for use with `--after`. Status samples and missing pages permit 1 through 1,000 entries. They bound both the returned index list and the memory reserved for that list. Opening and verification still cover the retained inventory. `receive` explicitly initializes/resumes cache state, while `status` and `missing` do not create or clean it. The example source is another local bundle file; obtaining that file over a LAN or WAN remains external to these commands.

The destination must already have its explicit exchange catalog and required storage capabilities. After complete transport, import with all identities and the destination's observed catalog head:

```sh
bimv exchange transfer import TARGET CACHE TRANSFER_ID --expected-manifest TRANSFER_ID --expected-bundle BUNDLE_CHECKSUM --expected-catalog-head TARGET_CATALOG --transaction TX_IMPORT --staging-directory STAGING
```

Import adds retained immutable history, catalog observations and received references. Existing local model branches remain unchanged. The returned catalog is a validated captured observation; another participant can make it historical immediately afterward. The implementation returns that captured result without a fallible post-ACK freshness read. Exact retained import retries follow the existing catalog-history rules; a no-change observation still requires current catalog context. See [offline exchange guards and retries](OFFLINE-EXCHANGE.md#guards-retries-and-manual-initialization).

A subprocess regression check paused reception after three chunks,
committed a new edit to the receiver's working branch and completed
reception in another process. Import and exact retry then used the
verified cache after the sender bundle and manifest were removed.
The local edit remained at the working branch head and the sender's
history was retained under a separate received reference.

### Resume a portable delta

For a replica that already has the declared base, exchange the
delta and its manifest instead of exporting the complete archive:

```sh
bimv exchange export-delta SOURCE DELTA --base BASE --expected-head HEAD
bimv exchange transfer prepare-delta DELTA MANIFEST
bimv exchange transfer receive CACHE DELTA MANIFEST --expected-manifest TRANSFER_ID --max-chunks-per-run 100
bimv exchange transfer import-delta TARGET CACHE TRANSFER_ID --expected-manifest TRANSFER_ID --expected-bundle BUNDLE_CHECKSUM
```

The sender can also choose the base from a recipient's
[revision offer](OFFLINE-EXCHANGE.md#portable-incremental-bundles).
When exporting a delta from an event-enabled source, select the
model closure explicitly with `export-delta --model-only`.
Use an archive transfer to retain event evidence as part of the exchange.
The output of `prepare-delta` includes the manifest ID, checksum,
base and head. The same `receive`, `status` and `missing` commands
operate on both manifest types. After all chunks are retained,
the sender artifact is unnecessary for import. The delta transfer
byte and row caps bound the artifact, while the native maintenance
caps govern verification of the potentially larger closures. The
source and target profile rules follow [portable incremental bundles](OFFLINE-EXCHANGE.md#portable-incremental-bundles).

### Send the scenes selected for retained revisions

After the receiving repository retains the model delta, send the matching
archived scenes as a separate portable directory:

```sh
bimv scene pack SOURCE SCENE_SET --revision HEAD
bimv scene unpack TARGET SCENE_SET --expected-index SCENE_INDEX
```

Repeat `--revision` to include additional retained revisions. Copy the full
directory and save the reported `scene_index` independently. The packer
includes the available detail and preview levels and reports selected revisions
without any scene in `missing_revisions`. The receiver verifies the complete
set and the exact project, revisions, and adapter bindings before installing
an entry. The current model branches and received references keep their heads.
Identical scene files are reusable. A different file at the same revision and
level causes a conflict before installation.

The default byte budget is 4 GiB, including the index and scene checksums.
A package may select up to 256 revisions. If installation is interrupted,
retry the same package and expected index. Scenes already installed with
identical bytes count as `already_present`. The directory can travel over a
shared folder or removable storage.

To send the same package over resumable SSH, prepare one fixed artifact:

```sh
bimv exchange transfer prepare-scenes SCENE_SET PREPARED --expected-index SCENE_INDEX
```

Serve `PREPARED/scene-set.bin` and `PREPARED/manifest.bin` with
`bimv exchange transfer serve` as a [configured SSH subsystem](#fetch-a-prepared-artifact-over-ssh).
Give the recipient the printed `transfer_id` and `scene_index` through a
trusted channel. The recipient can repeat the download with the same IDs:

```sh
bimv exchange transfer fetch-ssh HOST CACHE --expected-manifest TRANSFER_ID --max-chunks-per-run 64
bimv exchange transfer unpack-scenes CACHE INBOX --expected-manifest TRANSFER_ID --expected-index SCENE_INDEX
```

The existing, private `INBOX` must be outside `CACHE`. Unpacking rechecks
each block as it reads it, holds one cached block at a time, and writes the
original package to `INBOX/SCENE_INDEX` without a reconstructed carrier file.
It publishes the index last. A retry of the same transfer verifies the
complete existing package and can acknowledge it without writing another
copy. A different or corrupt package at that path is refused.
An interrupted directory publication can leave its reserved name present
without the index. Inspect that destination before attempting publication again.
The transfer defaults to 64 MiB of carrier bytes and a 30-second budget per
command. The editor has its own separate intake limits.

After receiving the matching model revisions, install the package with
`bimv scene unpack TARGET INBOX/SCENE_INDEX --expected-index SCENE_INDEX`, or
use the [live editor package intake](EDITOR-STDIO.md#receive-a-scene-package-during-an-edit).
Installation checks the target project, revisions and adapter bindings.
Scene transfer and model history are selected separately. A configured
endpoint serves only its prepared artifact, and a transfer identity is a
content pin. SSH authentication does not establish a scene author's identity.

### Resume a reference event

After [exporting an event](OFFLINE-EXCHANGE.md#transfer-a-retained-reference-event),
prepare a manifest and retain a bounded number of chunks per run:

```sh
bimv exchange transfer prepare-event ARTIFACT MANIFEST
bimv exchange transfer receive CACHE ARTIFACT MANIFEST --expected-manifest TRANSFER_ID --max-chunks-per-run 100
bimv exchange transfer import-event TARGET CACHE TRANSFER_ID --expected-manifest TRANSFER_ID --expected-bundle BUNDLE_CHECKSUM --expected-event EVENT_ID
```

Repeat `receive` with the same manifest until the cache is
complete. `prepare-event` prints the transfer ID, wire checksum,
event ID and artifact kind. Import accepts a complete capsule or a
thin artifact through the same command. Thin import requires all
advertised bases on the target. The transport byte budget covers
the received artifact. Native maintenance limits separately cover
the reconstructed capsule and its local dependency verification.
The importer retains the event without moving local branches.

## Fetch a prepared artifact over SSH

A sender can make one prepared archive, model delta or reference-event
artifact available through a read-only SSH subsystem. Use the same
`prepare`, `prepare-delta` or `prepare-event` command as for a local
transfer. Give the recipient the returned `transfer_id` through a
trusted channel. Keep both files available and unchanged until the
recipient has finished downloading.

The server administrator selects both paths. This example uses a
dedicated SSH account with read access to those files and no write
access to a project repository. Install BIMopen Versions on the serving machine
and configure the account to run only the fixed command:

```sshconfig
Subsystem bimv-transfer /usr/local/bin/bimv exchange transfer serve /srv/bimv/changes.delta /srv/bimv/changes.manifest
Match User bimv-transfer
    AuthenticationMethods publickey
    DisableForwarding yes
    PermitTTY no
    PermitUserRC no
    ForceCommand /usr/local/bin/bimv exchange transfer serve /srv/bimv/changes.delta /srv/bimv/changes.manifest
```

Authorize the intended recipients' SSH keys for that account. Both
artifact paths come from the server configuration. Every key
authorized for the account can read the entire
selected artifact if it knows the transfer ID. Treat the transfer ID
as a content commitment. Use separate access controls for other
projects and artifacts. Limit concurrent connections and sessions
through the SSH service according to the deployment.

On the recipient, configure an OpenSSH host alias with the account,
host, port and client key. Add the server key to the trusted host
list after checking it independently. An optional `--ssh-config`
uses an explicit local OpenSSH configuration file. The default is
the client's normal configuration. For example:

```sshconfig
Host project-source
    HostName source.example.org
    User bimv-transfer
    IdentitiesOnly yes
    IdentityFile ~/.ssh/bimv-project
```

```sh
bimv exchange transfer fetch-ssh project-source CACHE --expected-manifest "$TRANSFER_ID"
bimv exchange transfer import-delta TARGET CACHE "$TRANSFER_ID" \
  --expected-manifest "$TRANSFER_ID" --expected-bundle "$BUNDLE_CHECKSUM"
```

Use `bundle_checksum` from the fetch report. For other artifact kinds
use the corresponding `import` or `import-event` command above.
Fetch accepts `--subsystem` when the administrator uses a different
subsystem name. Use the same cache and transfer ID to retry after
disconnection or to continue a deliberately partial fetch with
`--max-chunks-per-run`. A new invocation verifies the retained chunks
and requests only those still missing. Fetch can finish without
opening the target project repository. Import performs the native
checks and retains the received data separately from the working
branch.

The client requires OpenSSH on its executable search path and
requires a trusted host key and public-key login. It disables
connection multiplexing, interactive authentication and forwarding.
The same command works on a reachable LAN host or a reachable remote
host through the SSH configuration, including an existing jump host
or VPN. Client SSH settings and the server account configuration are
part of the trusted deployment. See the [OpenSSH client manual](https://man.openbsd.org/ssh)
and [server configuration manual](https://man.openbsd.org/sshd_config)
for the subsystem and authentication settings.

### OpenSSH loopback qualification

A Linux run of `ecf1e72` used an isolated OpenSSH 9.6p1 server on
loopback and the system OpenSSH 10.2p1 client. Both repositories started
with the same opaque baseline. The server exposed the normal product
subsystem for a 3,149,053-byte portable delta. The client authenticated
with a temporary key and a pinned host key from a private test
configuration. The first connection fetched one of 29 chunks and
closed. The second connection resumed from the same cache and fetched
the remaining 28. Explicit import retained the expected incoming
revision, preserved the recipient's working branch head and restored
the original bytes exactly.

The keys, server configuration, repositories and build were temporary.
This verifies the actual OpenSSH client and server path on one machine.

A second run at `179c4db` terminated the subsystem after forwarding the
complete first chunk and 16 bytes of the second through the SSH stream.
The client reported an incomplete read. The cache retained exactly the
first verified chunk and listed the second as missing. Reconnecting to
the same endpoint fetched 28 chunks. Explicit import preserved the
working head and restored the original bytes exactly. The interruption
was injected in the subsystem, so this covers a truncated stream
through real SSH. A physical disconnect, LAN and WAN conditions, and
a deployment with multiple users remain separate acceptance checks.

On Linux, repeat the prepared-delta transfer and exact reconstruction
with an installed OpenSSH server usable by the current account:

```sh
BIMV_TEST_SSHD=/absolute/path/to/sshd cargo test -p bimv-cli \
  --test resumable_exchange loopback_openssh_resumes_model_delta -- --ignored
```

The test uses `ssh` and `ssh-keygen` from the executable search path.
It starts two loopback listeners with temporary keys and requires
the selected server's normal local runtime prerequisites. It uses
neither the system service nor a configured remote host. After one
complete chunk over a direct connection, it requests an unavailable
subsystem and checks the `ssh_interrupted` code and byte-identical
cache contents. It then uses OpenSSH `ProxyJump` with independently
pinned host keys to fetch only the remaining chunks. The relay allows
forwarding only to the fixture's source listener and disallows shell
and subsystem sessions. This uses the documented OpenSSH client and
server forwarding controls. [Client options](https://man.openbsd.org/ssh_config#ProxyJump)
[Server options](https://man.openbsd.org/sshd_config#PermitOpen)

A Linux run on 2026-12-30 with OpenSSH client 10.2p1 and server 9.6p1
passed the direct-to-relay sequence. Explicit import preserved the
working head and restored the expected bytes exactly. This is
single-machine evidence for configured SSH forwarding; multi-host
deployment, router behavior and WAN latency remain open.

### Transfer stream v1

The binary stream runs over the subsystem's standard input and output.
The client supplies only an artifact identity and chunk indexes.
Integers use big-endian encoding.

1. The client sends `GBXGET01` followed by the 32-byte expected
   transfer ID.
2. The source checks the ID against the configured manifest and
   sends its length as a `u32` followed by the existing canonical
   manifest. The client checks the length, framing, limits and exact
   ID before creating cache state.
3. A request consists of a `u16` count from 1 through 1,024 and that
   many `u32` chunk indexes. Indexes must strictly increase over
   the entire connection. The source checks each batch before
   sending its chunk payloads in order, with lengths determined by
   the manifest. The client verifies and durably retains each chunk
   as it arrives.
4. The client sends a zero count and closes its input to the
   subsystem. The source responds with `GBXDONE1` and exits.
   The client requires exact framing through EOF and a successful
   SSH exit. An interruption can leave useful verified chunks.

Both CLI ends apply the configured transfer duration even when the
stream is blocked. The library stream checks its budget at I/O
boundaries and leaves interruption of a blocking I/O call to the
transport owner. SSH authentication establishes the serving host
and the receiving SSH account access. BIMopen Versions authorship, model
admission, remote delta negotiation and shared checkpoints follow
separate contracts.

## Negotiate a model delta over SSH

Configure a subsystem for one source repository and one branch. Use
the same host-key and account restrictions as for prepared artifacts.
The SSH account runs only this fixed command and has the native
access required by the serving replica's protected storage.

```sshconfig
Subsystem bimv-delta /usr/local/bin/bimv exchange transfer serve-delta /srv/bimv/source --branch structures
Match User bimv-delta
    AuthenticationMethods publickey
    DisableForwarding yes
    PermitTTY no
    PermitUserRC no
    ForceCommand /usr/local/bin/bimv exchange transfer serve-delta /srv/bimv/source --branch structures
```

The source opens one verified read-only snapshot, selects from the
configured branch's ancestry, and stages the canonical delta in
temporary storage. The native read ends before the network sends
any model chunks. Use a closed or coordinated serving replica when
the backend requires exclusive ownership for a writer. Set the
server's `--staging-directory` for the wire artifact and its process
temporary directory for native verification scratch. Configure time and
byte limits for the deployment. For a source with reference-event storage, the
server must select `--model-only` explicitly to share model history.

On the recipient, point BIMopen Versions at a local replica of the same project
with at least one shared revision. The command reads local revision
hints and negotiates a delta for the current served branch tip:

```sh
bimv exchange transfer fetch-delta-ssh project-source TARGET CACHE --branch structures
bimv exchange transfer import-delta TARGET CACHE "$TRANSFER_ID" \
  --expected-manifest "$TRANSFER_ID" --expected-bundle "$BUNDLE_CHECKSUM"
```

The fetch report includes `selection`, `transfer_id` and
`bundle_checksum`. Use `--expected-head` to pin a known tip or ancestor.
Repeat `--branch` to offer additional local ancestry. If the source
finds no offered ancestor, expand the offer or obtain a verified
complete replica first.

After an interruption, `cache-list CACHE` can locate the transfer by
its `delta_head`. Use the returned `id` to request exact resumption:

```sh
bimv exchange transfer fetch-delta-ssh project-source TARGET CACHE --resume "$TRANSFER_ID"
```

The cached header retains the chosen base and head. The source
regenerates that exact delta even after the branch advances, provided
the selected head remains reachable and the canonical format still
matches. The recipient requests the missing chunks. If a disconnect
occurs before any header was retained, start negotiation again.
`--max-chunks-per-run` limits requested payload chunks, while the
header is retained separately. Native closure verification and
creation of the received reference occur during explicit import.

### Fetch from an offer file

When another local process owns the receiving repository, pass the
portable JSON offer from that process to the transport command.

```sh
bimv exchange transfer fetch-offered-delta-ssh project-source OFFER.json CACHE
```

Use the same SSH configuration and cache budgets as for
`fetch-delta-ssh`. The command uses the offer and cache independently
of the receiving repository. It
supports a pinned `--expected-head` and exact `--resume` with the
original offer. The owning process can verify and import the
completed cache entry. See the [editor intake sequence](EDITOR-STDIO.md#receive-remote-history-during-an-edit).

### Delta negotiation v1

The request starts with `GBXDEL01`, the 16-byte project ID and a
one-byte flag field. Bits 0, 1 and 2 indicate recipient DAG capability,
a 32-byte expected head and a 32-byte exact manifest ID respectively.
The optional fields follow in that order. A `u16` count from 1
through 256 precedes that many distinct 32-byte revision hints.
Exact resumption requires an expected head and a single base hint.
The server's configuration supplies the repository, branch and scope.

The source sends the existing length-prefixed manifest followed by
the 89-byte canonical delta header. The client verifies the header
against the committed prefix hash, project, DAG capability, head
and offered base before opening its cache. Both sides then use
steps 3 and 4 of the [transfer stream](#transfer-stream-v1).
The SSH session provides host and account authentication. Native
project authorship and shared confirmation use separate evidence.

## Synchronize a remote branch over SSH

Use the same `serve-delta` subsystem as for [model delta
negotiation](#negotiate-a-model-delta-over-ssh). Both ends must
support branch synchronization. One invocation checks one source
branch and retains its update under an immutable received reference.

```sh
bimv exchange transfer sync-ssh project-source TARGET CACHE --branch structures
```

The source first sends a bounded ancestry prefix. The receiver
looks for the nearest exact received reference and corresponding
receipt in that prefix and includes it in the local offer. This can
avoid resending earlier updates while the user works on a divergent
branch. `--offer-limit` bounds both revision prefixes. If an earlier
received head falls outside the source prefix, the ordinary local
branch offer still supplies candidate bases. Repeat `--branch` to
include other local work.

The result reports one of these states:

- `already_retained` records the observed source tip and the exact
  received reference. The idle path checks local reference and
  receipt metadata and avoids archive staging and cache creation.
- `partial` reports an incomplete transport, for example after a
  deliberate `--max-chunks-per-run` limit.
- `received` includes the transfer and native import reports after
  verification and durable retention of `received/closure/HEAD`.

A no-change observation reuses the earlier receipt. Complete closure
verification runs on native import. The receiver keeps its working
branch and decides when to integrate. The command holds the native
repository only for local operations, so close any standalone writer
when the backend requires exclusive access.

After interruption, find the transfer by `delta_head` in
`cache-list CACHE` and retry:

```sh
bimv exchange transfer sync-ssh project-source TARGET CACHE --resume "$TRANSFER_ID"
```

Exact retry fetches missing chunks for the pinned historical delta
and imports it after verification. A complete cached transfer is verified
and imported locally. Run another synchronization to observe a newer
source tip. A complete cached delta can also use `import-delta` offline.

### Watch a remote branch

Run `watch-ssh` in the foreground to repeat the same verified
synchronization pass:

```sh
bimv exchange transfer watch-ssh project-source TARGET CACHE --branch structures
```

Each pass gets a fresh time budget and releases repository and cache
ownership between local operations. The watcher emits one flushed
JSON record per attempt, with `api_version`, `attempt`, `ok`,
`retry_in_seconds`, and `resume`. Successful records include the
ordinary synchronization result. Failed records include `error`
and a code when available. A null retry delay marks the last pass.
Exit with the foreground interrupt key or set `--attempts` for a
finite run.

For a fixed revision with a prepared scene transfer on the same host, add:

```sh
bimv exchange transfer watch-ssh project-source TARGET CACHE \
  --scene-revision REVISION --scene-manifest SCENE_TRANSFER_ID \
  --scene-index SCENE_INDEX --scene-inbox INBOX
```

The watcher checks the exact received revision before requesting the
scene artifact. Scene chunks use the same cache and per-pass chunk allowance,
with a separate transfer deadline. The scene subsystem defaults to
`bimv-transfer` and can be selected with `--scene-subsystem`. A
`scene_delivery` result reports `partial` or `delivered`. The latter confirms
that the verified package is present in the inbox. The editor or a standalone
`scene unpack` still checks the adapter bindings when installing it. A scene
transport failure leaves already received model history retained. Each watcher
delivers one explicitly pinned scene package in this mode. If that package
is fully cached, the watcher verifies and delivers it locally after the
model synchronization pass. An explicit `--resume` with a fully cached
model delta therefore supports both steps while the source is unavailable.

A Linux run pinned the cached delta and the cached scene package for
the edited Casa revision, then invoked the watcher with an unavailable
SSH configuration. It retained the model reference and delivered the
verified scene package to the inbox with no new model chunks.

To discover scenes for successive received branch tips instead, configure a
scene subsystem for the same project and publish each prepared directory
under its exact revision ID:

```sh
bimv scene pack SOURCE SCENE_SET --revision REVISION
bimv exchange transfer prepare-scenes SCENE_SET PUBLISHED/REVISION --expected-index SCENE_INDEX
```

```text
Subsystem bimv-scenes /usr/local/bin/bimv exchange transfer serve-scenes /srv/bimv/scenes --project PROJECT
```

```sh
bimv exchange transfer watch-ssh project-source TARGET CACHE --discover-scenes-inbox INBOX
```

This opt-in mode trusts the authenticated host to advertise a manifest for
the received revision. Each request carries the exact project and revision.
The endpoint serves only prepared directories from the configured root.
The receiver checks the manifest, project, index and requested revision before
making any package available. If no package has been published, the result
is `not_published`, and later passes can retry while that revision is the
observed tip. An incomplete local publication is also unavailable until its
manifest becomes visible. A running watcher skips a successfully delivered
tip. The fixed package mode still supports independent digest pins for both
the manifest and index.

A Linux loopback run at `52ffd7d` used both OpenSSH subsystems and the
edited Casa BIMopen 2027 revision. The first watch pass retained the
91,958-byte model delta and reported that its scene was not yet
published. After publication under the exact revision ID, the next
pass reused the model receipt and delivered the scene package. A third
pass reused the model receipt without requesting the scene again.
The three passes used one leased model connection and two scene
connections. Installing the package with an independently supplied
index and exporting the scene returned the original 755,458 bytes
exactly. The baseline working head and source fixture bytes stayed
unchanged. This qualifies discovery, delayed publication and exact
attachment through the real loopback transport for this model.

The default successful interval is five seconds. SSH interruption
and storage contention trigger exponential backoff, capped at
60 seconds by default. Use `--interval-seconds` and
`--max-backoff-seconds` to configure both. The default stops at
eight consecutive retryable failures. `--max-consecutive-failures 0`
keeps retrying with the same delay cap. An SSH session that closes
before its protocol response is reported as an interrupted SSH
subsystem stream. Both one-shot commands and watchers report
`ssh_interrupted` in the structured error. The ordinary SSH
diagnostics remain on standard error and may identify an unavailable
server, SSH refusal or an application refusal. A failure during SSH
cleanup cannot replace a local validation or storage error that stopped
the stream. Local integrity and uncertain storage errors stop the watcher
so the operator can inspect them.

If the delta prefix reached the durable cache, the next attempt
requests the same manifest and the missing chunks. If a complete
verified transfer is waiting for a local repository lock, retry
uses the cache directly. After a process restart, pass
`--resume "$TRANSFER_ID"` using the last emitted ID or
`cache-list CACHE`. If all chunks for the pinned transfer are present,
`sync-ssh` and `watch-ssh` verify and import it locally without contacting
the source. Missing chunks still require the authenticated source. The
watcher preserves working branches and retains received references for
explicit integration.

The normal cache policy retains downloaded artifacts. For a
long-running watcher, opt in to retiring each delta after native
import:

```sh
bimv exchange transfer watch-ssh project-source TARGET CACHE --retire-completed
```

The watcher retires the exact admitted transfer and the chunks from
that transfer that no surviving manifest references. The native
repository retains the imported revision, history and receipt.
Successful events include a separate `retirement` report. If
retirement fails after a successful import, the event includes the
native result and `retirement_pending`; retryable contention waits
before starting another transfer.

A restart with the flag can finish a recognized pending retirement
for the same physical target replica and exact retained receipt.
A recovery-only pass reports `cache_retired`. If the process exits
after import and before writing a valid retirement plan, use the
retained transfer ID with `--resume` to reverify it and retire it.
A malformed control file or another maintenance operation requires
explicit inspection. When the watcher receives the revision selected by
a fixed scene package, it keeps the model transfer in cache until scene
delivery succeeds. A partial scene delivery or a delivery error reports
the model transfer ID in `resume`. Reuse it to continue the same
delivery. A complete scene cache can also be recovered independently
with `unpack-scenes`, using its own manifest and index.

A Linux check at `3b06b6b` resumed two fully cached Casa transfers with
an unavailable SSH configuration and `--retire-completed`. The watcher
retained the exact received model reference and removed its delta
transfer from cache. The scene transfer remained complete, and the
inbox package was byte-for-byte identical to the original packed
directory.

A follow-up Linux run on the same pair supplied an incorrect scene index.
The watcher kept the model transfer and reported its resume ID. A second
offline run with the correct index delivered the byte-identical scene
package and retired the model transfer only afterward.

The [cache lifecycle
limits](TRANSFER-CACHE-LIFECYCLE.md#resource-limits) govern each
retirement separately from the synchronization pass.

### Reuse the SSH session

With an updated `serve-delta` subsystem, opt into session
framing from the client:

```sh
bimv exchange transfer watch-ssh project-source TARGET CACHE --session-rounds 4
```

The flag allows 1 through 32 rounds per connection. The default
of 1 uses the single-pass protocol for compatibility with earlier
servers. The client renews its connection at the round limit or
before the next configured wait would consume its lease. Server
and client use their existing transfer duration limits. Each round
gets a fresh source snapshot, and the source closes that snapshot
before sending model chunks. The source holds the SSH process
between rounds while model and cache ownership is released.

A disconnect invalidates the current byte stream. The watcher's
normal retry opens another authenticated connection and uses the
exact cached transfer when its prefix is already durable. Successful
earlier rounds retain their normal native receipts.

A Linux loopback run at `de39d2a` used an actual OpenSSH client and
server with `--session-rounds 4`. The source and receiver began from
the same opaque baseline, and the receiver already held a divergent
local edit. The watcher imported a 21-chunk source delta, recognized
the unchanged tip on the next pass, imported an 18-chunk delta after
the source advanced, and recognized the unchanged tip again. The
second download selected the first received revision as its base.
The server logged one successful SSH login for all four passes.
Both received files and the divergent working file restored exactly,
and the receiver's working head remained unchanged. This check covers
leased watch over loopback with explicit local integration still
separate. It does not qualify shared admission or network latency.

A second loopback run at `f661332` used the retained before-and-after
Casa BIMopen 2027 archives. The watch received the edited revision
as 67 chunks carrying a 91,958-byte native delta. Its second pass
recognized the same tip over the same authenticated connection.
Export reconstructed 823 archive records from the receiving
repository. Reimporting the reconstruction against the source tip
reported an unchanged archive projection. The receiver kept the
original Casa revision on its working branch and both input files
retained their original checksums. This qualifies exact archival
record synchronization over SSH for this model pair. It does not
exercise semantic merge or modify a model open in BIMopen.

Session v1 starts with `GBXSES01` and one byte for the maximum
number of rounds. The server responds with `GBXSES01` and the
remaining lease in big-endian `u32` milliseconds. Each round
then uses `GBXSYN01` or the existing `GBXDEL01` exact delta
request. The completion marker ends each round without closing
the stream. `GBXEND01` requests final closure and is followed
by the completion marker and EOF.

### Branch synchronization v1

The client sends `GBXSYN01`, its 16-byte project ID, one byte for
DAG support, and a big-endian `u16` ancestry limit from 1 through
256. The server reads a verified snapshot of the configured branch.
It sends the project ID, its DAG flag, a `u16` count and that many
distinct 32-byte revision IDs, with the observed tip first.

Action byte 0 closes the observation with the ordinary stream
completion marker. Action byte 1 carries the existing
`GBXDEL01` request, pinned to the observed tip. The server
rechecks reachability in the export snapshot before it prepares
a delta. The working branch and shared-confirmation policy remain
separate from this LocalDraft transfer.

## Create a complete replica over SSH

Publish a canonical LocalDraft backup on the source machine. The
checkpoint contains every branch and the full retained history of
that repository. Grant access only to recipients authorized to read
that complete history. Keep the backup and its manifest unchanged
while they are available for download.

```sh
bimv backup SOURCE /srv/bimv/checkpoint.backup
bimv exchange transfer prepare-replica /srv/bimv/checkpoint.backup /srv/bimv/checkpoint.manifest
```

Prepare checks the backup header, declared row limits and checksum.
Configure an SSH subsystem with a fixed pair of read-only files.
Use a dedicated account and the same host-key and account controls
as for [prepared artifact transfer](#fetch-a-prepared-artifact-over-ssh).

```sshconfig
Subsystem bimv-replica /usr/local/bin/bimv exchange transfer serve-replica /srv/bimv/checkpoint.backup /srv/bimv/checkpoint.manifest
Match User bimv-replica
    AuthenticationMethods publickey
    DisableForwarding yes
    PermitTTY no
    PermitUserRC no
    ForceCommand /usr/local/bin/bimv exchange transfer serve-replica /srv/bimv/checkpoint.backup /srv/bimv/checkpoint.manifest
```

On the receiving machine, configure an OpenSSH host alias for the
account. Obtain the project ID and, to pin a specific checkpoint,
the snapshot reported by the backup or prepare command through a
trusted channel. Without `--expected-snapshot`, the configured
authenticated endpoint selects the published checkpoint.

```sh
bimv exchange transfer clone-ssh project-source NEW_REPLICA CACHE \
  --project "$PROJECT" --expected-snapshot "$SNAPSHOT"
```

The target path must be new, outside the transfer cache, with an
existing parent directory. BIMopen Versions verifies the checkpoint and all
native history and resources before publishing the new physical
repository. Clone can return a partial cache when
`--max-chunks-per-run` limits the request. The result reports
`destination_created` and, upon successful restore, the verified
`backup` report.

Use the transfer ID from `result.transfer.transfer_id` or find it
by `replica_snapshot` in `cache-list CACHE`. Retry with
`--resume "$TRANSFER_ID"` against the same published checkpoint.
The source project can advance while the checkpoint files stay
available.

### Restore a replica from removable storage

Copy both the checkpoint and its manifest to a removable drive. Keep the
transfer, project and snapshot IDs reported by `prepare-replica` with the
handoff. Use a private local cache on the destination machine, under a
directory that other accounts cannot replace.

```sh
cache_parent=$(mktemp -d)
CACHE="$cache_parent/transfer-cache"
bimv exchange transfer receive "$CACHE" DRIVE/checkpoint.backup DRIVE/checkpoint.manifest \
  --expected-manifest "$TRANSFER_ID"
```

If the copy stops, rerun the same command with the same files, IDs and
cache directory.
Once `transport_complete` is true, the drive can be removed. Restore from
the local cache into a new directory:

```sh
bimv exchange transfer restore-replica NEW_REPLICA "$CACHE" "$TRANSFER_ID" \
  --project "$PROJECT" --expected-snapshot "$SNAPSHOT"
```

The [Garden restore qualification](BENCHMARKS.md#offline-garden-replica-restore-2026-12-24)
exercised interrupted receipt and exact offline restoration, including the
retained review discussion.

Cache transport and staged restoration require space for the
retained blocks, assembled archive and native repository. Configure
the wire, native row, time and cache limits for larger projects.
The current native restore publication uses a new destination
directory and reports an uncertain storage outcome if the final
publication fails after directory creation. Inspect that destination
before deciding whether to retry under a different path.

This bootstraps LocalDraft history. It establishes a fresh local
physical replica using the normal storage floor. Project credential
enrollment and shared confirmation follow separate protocols.

### Replica stream v1

The request contains `GBXREP01`, the 16-byte project ID, and one
flag byte. Bit 0 indicates a 32-byte expected snapshot. Bit 1
indicates a 32-byte expected manifest ID. The optional fields follow
in that order. The server checks the request against its configured
manifest before sending a length-prefixed manifest. The client
checks the same fields before opening the cache, then uses steps 3
and 4 of the [transfer stream](#transfer-stream-v1).

The fixed-block manifest uses `GBRPMAN1` and payload profiles
`(4, 0)`. It commits the project, the raw backup's canonical
checksum, total byte length, and ordered 1 MiB blocks. The final
block may be shorter. The checksum and snapshot fields both carry
the canonical backup checksum. Block descriptors use tag 6 and no
object identity. Native object and history limits are independent
of the number of block descriptors. Restore verifies both the
cached block bytes and the complete native archive, including the
project ID read from its actual header.

## Independent resource limits

Transfer `Limits` intersect the caller's `ExchangeLimits`; they never widen native budgets. All transfer subcommands accept the existing exchange/catalog/maintenance flags and these transfer-specific caps:

| CLI flag | Default | Scope |
|---|---:|---|
| `--max-transfer-bytes` | 64 MiB | Complete bundle and per-transfer assembly size |
| `--max-transfer-chunks` | 100,000 | Manifest descriptors |
| `--max-transfer-chunk-bytes` | 17 MiB | One row chunk or replica block and its read buffer |
| `--max-transfer-manifest-bytes` | 16 MiB | Canonical encoded manifest |
| `--max-transfer-metadata-bytes` | 1 MiB | Exchange metadata |
| `--max-transfer-scratch-bytes` | 16 MiB | Native replay and typed-audit scratch ceiling |
| `--max-transfer-objects` | 80,000 | Native object rows |
| `--max-transfer-branches` | 10,000 | Native reference rows |
| `--max-transfer-transactions` | 10,000 | Transaction plus reference-event rows |
| `--max-transfer-seconds` | 30 | Cooperative transfer-owner/CLI operation duration |
| `--max-transfer-cache-bytes` | 512 MiB | Retained deduplicated chunk-file bytes |
| `--max-transfer-cache-entries` | 100,000 | Retained chunk files |
| `--max-transfer-sessions` | 16 | Retained transfer directories |

A Sender or Receiver retains one owner deadline across its calls; reconstructing a new owner or starting another CLI invocation starts a new allowance. Nested native work inherits remaining time. Limits are capacity ceilings, not reserved physical disk or RSS. Retained manifest and assembled files, bounded unpublished temporaries, caller buffers, manifest metadata and stream buffers are separate from the deduplicated chunk-byte counter and native scratch ceiling.

Publication shares the six cumulative typed reference-event audit axes across the preliminary verification and subsequent import: immutable fetches, immutable bytes, workspace revisions, row work, delta work and model edges. Earlier work is deducted before later passes. Scratch and decision-byte limits are serial peak bounds, not sums; duration is inherited rather than reset. `TransferImportReport.verification` and `.import` expose the distinct completed phases, and their nested reports keep typed work observable. A successful chunk hash does not bypass any native pass.

## Explicit boundaries

Complete archive export, native archive manifest preparation, final archive verification and history union can each traverse complete retained history. Portable deltas avoid transferring base objects, but export and import still verify the selected base and head closures. Direct native-row admission, persistent verification authority, resumable native transactions, live editor synchronization and semantic model validation remain separate contracts. Transport completion alone never moves a model head or executes an imported reference event. Reference-event evidence is retained and verified under the existing core contract.

SSH can bootstrap a complete LocalDraft replica, fetch a prepared artifact, negotiate a delta, or check and retain one configured branch's latest update. Automatic checkpoint publication, project credential enrollment, durable remote acknowledgments, relay deployment and automatic conflict policies remain separate work.

## Read-only operational discovery

Use [cache listing and maintenance observations](TRANSFER-CACHE-DISCOVERY.md) to inspect existing transfers or recover the exact context of a retained plan without initializing, resuming or repairing cache state.
