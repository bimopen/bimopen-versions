<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Local web view

BIMopen Versions can serve a browser view for one repository selected when the
command starts:

```sh
bimv web ./project.bimv --project "$PROJECT_ID"
```

The **Profile** link shows the current repository. To start on a named
profile with several repositories, pass a workspace manifest:

```sh
bimv web --workspace ./workspace.json
```

```json
{
  "profile": {
    "name": "Alex Rivera",
    "handle": "alex",
    "bio": "Architecture and model coordination."
  },
  "repositories": [
    {
      "slug": "courtyard",
      "path": "./courtyard.bimv",
      "project": "01010101010101010101010101010101",
      "title": "Courtyard",
      "description": "Concept design and review revisions.",
      "model_name": "courtyard.bpr",
      "featured": true
    }
  ]
}
```

Paths resolve relative to the manifest. Each entry must supply the
repository's expected project ID. The command keeps up to 32 explicitly
listed repositories open for the session and uses any archived scenes they
already contain. The Overview lists featured repositories. The Repositories
tab supports search, alphabetical sorting and a featured filter. The profile
is a display label for this local session. The private link grants access to
all repositories in its manifest. The browser receives display metadata and
local routes. Filesystem paths stay on the service side.

Pass `--title "Project name" --model-name model.bpr` to label the browser
view. These optional names apply to the session. They do not refer to files
on the local filesystem.

In **Compare**, choose two branches and select **Branch history** to see
the number of saved revisions unique to each branch and shared by both.
The comparison follows every merge parent. Select **Compare in 3D** or
**Compare text** to inspect the saved contents separately. The history
view was checked in Chrome on a retained Casa fixture in both branch
orders.

For a repository containing one opaque text file, display a name such as
`README.md`, `LICENSE` or `notes.txt`. The branch page and history then open
the exact saved file. The local service reconstructs and verifies up to
1 MiB of UTF-8 text. Markdown names open a formatted CommonMark preview with
a source toggle. HTML is shown literally, and link and image labels do not
load their URLs. The formatted preview also limits formatting complexity.
Use **Compare text** for two branch tips or compare a historical revision
with a parent. For a merge revision, choose the parent in the history entry.
The comparison preserves line endings and marks
a missing final newline. It is bounded to 4,096 lines per file, with a
separate budget for unmatched lines. This view does not add a shared
project file tree.

A headless Chrome check exercised both comparison paths and verified line
numbers, the missing final newline indicator and literal display of script
markup.

Attach scenes exported by the model host with
`--scene-file original.gbsc --scene-file updated.gbsc`. Each scene is bound
to one retained revision. The local service verifies the complete wire data
and checks its project and adapter declaration before it starts listening.
It accepts up to 16 files, up to 32 MiB each and 64 MiB total. Treat an
attachment as a rendering supplied by the generating host. Geometry
coverage is shown in the viewer. Add `--save-scenes` to retain the supplied
scenes under `scenes` in the repository. Later sessions automatically open
those scenes for the corresponding revisions. Keep that directory when
copying the local repository. A backup can also include the archived scenes.

Use the scene commands to manage the same archive with the web service
stopped. The format host supplies a GBSC file generated from the exact
retained revision:

```sh
bimv scene status ./project.bimv "$REVISION"
bimv scene attach ./project.bimv "$REVISION" ./model.gbsc
bimv scene export ./project.bimv "$REVISION" ./shared-model.gbsc
```

Status reports `available: false` for a retained revision with no saved scene.
A corrupt scene or an unknown revision produces an error. Attach verifies the
complete file and its project, revision and adapter declaration before saving.
It accepts files up to 32 MiB and can be retried with the same bytes. Export
writes the original GBSC bytes to a new file. Give that file to a participant
who already has the exact model revision. They can attach it to their copy and
open the model in the viewer. Only one BIMopen Versions process owns the repository at a
time, including an editor service started with `serve-stdio`. A host using
that service can [deliver a scene through the editor session](EDITOR-STDIO.md#archive-a-host-generated-scene). It can also
[open a read-only preview in the same process](EDITOR-STDIO.md#preview-the-project-while-editing).

On event-enabled replicas, **Branch history** includes **Rebase history across
branches**. Each retained event opens the exact before and after revisions
and offers their comparison. These recorded revisions remain available after
the working branch advances. A 3D comparison requires compatible scenes for
both revisions, as with other revision comparisons.

A Linux smoke check at source commit `26f7e68` opened a replica with a
received rebase event in Chrome 159. It opened the event list, selected each
historical revision and verified the displayed identities. The fixture
had no scenes, so the 3D view reported them unavailable. Its **Record details**
action compared the exact pair, and refreshing the history still showed one
retained event. This check covered navigation and fallback on the received
event; it did not measure rendering performance.

## Back up a project with archived scenes

```sh
bimv backup ./project.bimv ./portable-project --include-scenes
bimv restore ./portable-project ./restored.bimv \
  --expected-snapshot "$SNAPSHOT" --expected-scene-index "$SCENE_INDEX"
```

Copy the entire output directory. It contains the ordinary history backup,
the archived preview and detail scenes, any spatial sets, and a versioned scene index. The
backup report gives the history `snapshot` and the separate `scene_index`
digest. Retain the expected digests independently when verifying a received
copy. The ordinary `bytes` field counts history. `scenes.bytes` counts all
archived preview and detail scene files including their checksums. When
present, `spatial.bytes` counts raw tiles and their indexes.

The byte budget covers history, scenes, and index together. The deadline is
shared. A package can contain up to 4,096 scene files. Restore verifies
checksums, exact revision and adapter bindings, and the complete scene set in
private staging before publishing the destination. The restored repository
can serve the archived scenes and spatial tiles immediately. For a replica that already has the desired
history, send a [scene selection package](RESUMABLE-TRANSFER.md#send-the-scenes-selected-for-retained-revisions)
instead of a full backup.

The command binds an ephemeral port on IPv4 loopback, prints a private session
link to stderr, and keeps that repository open until the process exits. Open
the printed link in a browser on the same computer. It displays the selected
project ID without revealing the local repository path. The page shows local
branches in name-ordered pages of at most 64, bounded pages from retained
revision history, and local review summaries. A review can be opened to inspect
its observed branch revisions and bounded, newest-first immutable event
history, including comments and their declared anchors. An open review accepts
an unattributed local comment on the whole project or an exact revision from
the proposal. A revision-anchored event can open the retained model or file.
Element and property anchors can open their exact revision. Selecting a
mesh directly requires an explicit adapter mapping from the anchored
record to the retained scene. The review labels unattributed comments
and signed comments separately. The browser enables local review writes
on LocalDraft repositories; authority-enabled repositories expose review
history for reading. An attached signed comment shows its
original text and the link to the anchored revision. Its event details
show the original author and author action, and the separate action of
the user who attached it. The CLI currently performs the signing and
attachment. These
identifiers are retained evidence; use the signed comment inspection
command to verify historical authorship against independent trust.
The write route requires the per-run bearer
token, an exact same-origin header, JSON content and a bounded request body;
the core checks the exact review head and transaction ID. Reusing the same
request after a lost reply is idempotent. The browser keeps the pending
request, including its original text, anchor and transaction, when another
proposal is opened in the same tab. Return to the original proposal to
retry it. On Casa, a Chrome check discarded an already accepted response,
opened another proposal, then returned and retried the same request.
The discussion retained one comment with its original anchor. A Chrome WebGL2 check on Casa saved a revision-anchored
comment, opened its exact revision, and returned to the same discussion.
From a received branch in History, **Start local review** can fill a
proposal with that received revision as the source and the selected
working branch as the destination. Enter a review title and submit to save
the proposal. Preparing or saving the review leaves both model branch
heads in place. The action is available when the viewer permits review
writes and the two selected revisions differ.
A Chrome check used an independently pulled Casa revision, selected
its ancestor on a working branch, and opened and saved the prefilled
proposal. Both model branch tips matched their original revision IDs
after the server shut down. The browser can open local review proposals without updating the model branch
heads. The home page has a branch selector
above a single model entry. When opening a project with an empty main,
the page prefers a saved working branch among the loaded branches, with
received revisions still accessible in the selector. Refresh retains the
loaded history when the selected branch and exact head are unchanged.
If that branch falls outside the first page, the browser checks it
by name and keeps it above the page results. The continuation cursor
still follows the ordinary branch pages.
If a native publication holds the storage floor, the branch page
returns a retryable response without replacing the visible branch list
or selection. The browser retries the same page up to twice using the
server's retry delay. If the floor remains busy, refresh or retry loading
the next page.
The page reads the exact head's message without
traversing the revision graph. Selecting the model opens its read-only viewer
at that revision. Branch history allows opening an older revision and
comparing a revision with its single parent. Saving a model revision does not
automatically generate a scene. The UI does not verify the commenter's identity,
accept remote connections, or synchronize replicas.

A host can also archive a smaller GBSC with
`bimv scene attach PROJECT REVISION PREVIEW.gbsc --level preview`. Add
`--level preview` to `scene status` or `scene export` to select this copy.
The preview has a 2 MiB and 10,000-object limit. When opening a single
revision, the viewer shows a verified preview first if supplied and loads the
detail scene in the background. Use the same revision, view scope, bounds,
units and coordinate system for both files.

Use **Compare in 3D** to overlay two branch heads, or use the comparison
button on a revision with one parent. Additions are green, modifications
yellow, removals red, and unchanged geometry translucent gray. When the
geometry changes, the previous shape appears in translucent yellow with a
dashed outline. Click a change to center the element and open its properties. The overlay needs two compatible
scenes with permanent element identities. When either scene has partial
coverage, elements visible in only one scene remain gray.

**Record details** reports raw record-key additions, removals and
modifications for the exact comparison endpoints. Record addresses and before/after blob IDs are hidden under
technical details. The comparison uses the editor protocol's synchronous
tree-diff limits: at most 4,096 changed records, 100,000 node reads, 16 MiB of
encoded nodes, and 400,000 units of traversal work. The response is all-or-error;
it never displays a partial diff. The browser renders at most 50 rows at a time
and includes the exact revision IDs used by the comparison. The count summary
describes stored records, not BIM elements or semantic changes. The model-viewer
direction and adapter boundary are recorded in the [viewer design](WEB-MODEL-VIEWER.md).

Branch names can be filtered case-insensitively among the pages already loaded
in the browser. The result count identifies how many loaded entries match; it
does not search branches that have not yet been loaded.

This is an advisory record diff. It does not read record payloads or establish
complete revision closure, integrity of skipped equal subtrees, stable identity
across adapters, BIM semantics, or merge validity. Equal content-addressed
subtrees are skipped by the core comparison.

The browser assets are embedded in the binary and make no external requests.
The listener rejects non-loopback peers, requests for another Host, request
bodies on read routes, cross-origin API calls, and API requests without the
per-run random bearer token. Comment writes require an exact same-origin Origin
header and accept at most 12 KiB of JSON. The token is placed in the URL
fragment, which browsers do not send in HTTP requests. Responses disable
caching and framing. Request lines, headers, body size, history pages, and
graph work use explicit limits.

History uses the core's bounded all-parent ordering. The service retains at
most one ordered index for the selected branch tip and reuses it as older pages
are requested; selecting another branch or observing a new tip replaces that
index. The initial request still walks the complete bounded graph, up to the
core default of 100,000 revisions, and this limit is not a process-memory or
latency guarantee.

**New review** records a proposal for the exact saved heads selected
from the loaded source and destination branches. The core verifies those
heads and their ancestry before publication. Leave the merge base field
empty to use the unique common merge base; if several bases exist, enter
an explicit common ancestor. **Find common bases** lists the maximal common
ancestors of the displayed revisions. Select one to fill the merge base field.
The same control is available when replacing a proposal. A change to either
selected revision clears the previous choice. In Chrome on Casa, both
opening and replacing a proposal retained the selected base and showed
the relocated sofa in the 3D comparison. The operation retains only a
local proposal. **Close review** records a
reason against the exact discussion head, preserving its earlier comments
and anchored revisions. If the discussion advances, the browser reloads
it before another closure attempt. The model branches remain unchanged.
When either branch advances, **Replace proposal** opens a new proposal at
the displayed heads and records why the previous one was superseded. Both
changes are saved together. The original comments and anchors remain in
the previous proposal, with links between both proposals. If either branch or
the discussion advances again, reload the proposal before submitting.
After an uncertain reply, retry with the same request in the same tab.
In a Chrome check on Casa, the browser discarded an accepted response and
sent the identical request again. The original discussion retained its
comment and one supersession event. Both links opened the corresponding
proposal, and the replacement's 3D comparison showed the relocated sofa.
The editor preview remains read-only.

A proposal can open a comparison from its recorded merge base to its
recorded source. If a candidate was retained, a separate comparison uses
the proposal's recorded destination and candidate. These actions use the
recorded revision IDs even after the working branches move. Return from the
3D viewer with **Review** to continue reading the same proposal. On the
archived Casa pair, a Chrome WebGL2 check opened both actions from one
local proposal, showed the modified sofa and returned to the same
proposal before opening the recorded candidate.

Review event pages use the core's bounded immutable review-history reader.
The selected review ID and optional exact event cursor are parsed strictly;
each response contains at most 64 events. The browser renders stored text as
text content and does not interpret it as HTML. Local review history is not
an authenticated shared discussion or evidence of verified user identity.
The review list also follows the core's exclusive transaction-ID cursor, with
at most 50 proposals per request, so older reviews remain reachable without
one unbounded response.
Branch paging uses the core's exclusive branch-name cursor; slash-containing
names are URL-decoded before the core validates the cursor. The name filter
searches only branches already loaded into the browser; it does not fetch or
scan the entire branch catalog.

This is a local view, not a collaboration server. It does not expose a LAN or
WAN endpoint, establish shared user identity, synchronize replicas, or provide
GitHub-style review and branch protection. The process owns the local
repositories for the session. Press Ctrl-C in the terminal to stop it before
opening any of them from another BIMopen Versions process. On Unix, SIGTERM and SIGHUP
also request an orderly stop. The service interrupts any open connection and
finishes an active repository operation before releasing the repositories.

### Preview a saved PNG

An opaque repository configured with a `.png` model display name opens
the selected revision as a static PNG. The browser requests the exact
revision through the existing authenticated local session and displays
the returned bytes with a temporary object URL. The preview permits up
to 4 MiB, 8,192 pixels on either axis and 16 million pixels overall.
Animated PNG is refused, and malformed streams or failed browser
decoding produce an error. The preview does not load external image
URLs. This viewer applies to the project's current single artifact.

Choose **Compare images** in the Changes tab to open two saved PNG
revisions side by side. Each pane identifies its branch and exact
revision and reports the decoded dimensions. Both images independently
use the same revision and PNG checks as the single preview. Opening a
new comparison or leaving Changes cancels pending requests and releases
the previous image URLs.

### Download an opaque file revision

Open a saved file from Project files or History and choose **Download
saved file**. Files with no built-in viewer open in a download-only
panel. The browser requests the selected immutable revision, verifies
through the opaque adapter and saves the original bytes as a local
attachment. The server requires the local session, verifies and stages
up to 64 MiB in a private temporary file, and sends the attachment only
after successful verification. Preview limits are independent. Use
`bimv opaque export` for larger files.

### Preview a saved CSV or TSV table

Configure the opaque project's model display name with a `.csv` or `.tsv` suffix
to open the selected revision as a table. The first row supplies column
headings. The reader accepts UTF-8, quoted and multiline fields, and
comma or semicolon separators. It uses semicolon when the heading row
contains an unquoted semicolon and no unquoted comma. TSV always uses tabs. The preview
requires a consistent column count and shows at most 500 data rows by
128 columns. Cell values are displayed as text, including formulas and
markup. The source view and download retain the original file.
