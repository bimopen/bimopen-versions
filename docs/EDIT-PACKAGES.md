<!-- SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Exact opaque-edit preimages

`edit::EditPackage` owns the exact inputs required to derive a signed `EditIntent`: project ID, stable branch ID, existing local-draft request, explicit read expectations, and a complete declared resource graph. The package does not apply a model change, authenticate an author, infer BIM semantics, or establish that a branch ID currently maps to a particular repository reference.

## Content commitments

The change-set root hashes the existing profile-1 canonical request preimage. It therefore binds project, transaction ID, branch name, optional expected revision, message, sorted element identities, exact previous blob expectations, deletion markers, and replacement bytes. Moving the request types into the portable `draft` module preserves the existing native request fingerprints and blob IDs.

Every signed write requires a matching read expectation, including an explicit absence for insertion. Reads and writes are unique and ascending by element ID. The read-set root commits all declared reads, including write preconditions and additional read dependencies. A future adapter must discover all semantic dependencies; an opaque-value profile cannot prove the absence of undeclared dependencies, query matches, coordinate-system changes, or host/type constraints.

For an empty branch, `empty_base(project, branch)` derives a domain-separated commitment to that project and stable branch. It does not use an all-zero sentinel, create a revision, or assert branch existence. A real existing revision remains its ordinary content identity.

Resources have explicit kinds. A blob owns exact bytes and cannot declare children. A manifest owns a unique ascending list of typed resource dependencies and no opaque payload. Resource IDs hash the exact kind, payload, and dependency list. The complete resource set is ordered by derived content identity and separately committed by the edit intent.

All declared dependencies must exist in the package with the declared kind. Iterative color traversal rejects cycles and avoids recursive stack growth. It visits each dependency once with logarithmic identity lookup. A valid resource set is complete for its **declared graph**; it cannot infer references embedded in opaque bytes.

An empty resource set has an explicit canonical preimage and hash. The read encoding also defines an empty list, but a valid package requires a nonempty write set and matching reads, so it rejects an empty read list. A caller cannot substitute an arbitrary hash as proof of emptiness. Package identity also binds the stable branch ID and all retained preimages.

## Encoding and limits

The experimental opaque-v1 profile uses separate byte domains for package, reads, resources, resource-set manifests, and empty-branch bases. Integers and lengths are fixed-width big-endian, options and kinds have explicit tags, and identifiers are raw fixed-width bytes. JSON is a transport view; signatures bind the derived binary commitments.

Reads and resources are each bounded to 100,000 entries, resource edges to one million, and aggregate resource payload to 16 MiB. Replacement plus resource payload must fit `Limits::max_commit_bytes`. Existing draft limits also bound change count, replacement size, and the profile's 4,096-byte message ceiling. Library callers must bound transport bytes before deserialization. The CLI limits package input to 32 MiB.

```sh
gitb inspect-edit edit-package.json
```

Inspection returns exact package identity and derived intent. It explicitly reports `model_applied: false` and `semantic_dependencies_inferred: false`.

## Native realization integration

The native [signed realization profile](SIGNED-REALIZATION.md) now derives these roots from the supplied immutable inputs, compares the entire signed intent, verifies historical attestation and presented-policy permission, resolves the stable branch ID, checks real read/write expectations and declared resource closure, and atomically retains payloads, signature evidence, revision, reference update, and replay receipt. An unrelated valid signature cannot relabel a draft revision as its original author. Only ordinary signed edits are applied by this profile; shared admission and semantic integration remain unfinished.

Its persistent `EditDescriptor` normalizes replacement blobs and resources into content references. The descriptor ID hashes a separate domain and canonical descriptor JSON; it differs from the full transport package identity. This preserves exact request/intent reconstruction while deduplicating shared resource bodies. Signed realization uses fixed `Limits::default()` caps regardless of configurable native draft-import limits.

Input packages currently own resource bytes. Native realization deduplicates retained resources on disk; avoiding repeated input/preimage copies still needs a qualified object/staging interface. The [journal](AUTHORITY-JOURNAL.md) retains signed intent only; storing an envelope there does not automatically retain this package or referenced content. C-02 shared realization and independent-edit admission remain unfinished.
