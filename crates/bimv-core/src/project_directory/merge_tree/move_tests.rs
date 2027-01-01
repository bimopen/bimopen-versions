// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

const LIMITS: DirectoryTreeMergeLimits = DirectoryTreeMergeLimits {
    encoding: DirectoryEncodingLimits {
        max_entries: 8,
        max_name_bytes: 256,
        max_encoded_bytes: 1024,
    },
    max_depth: 4,
    max_reads: 256,
    max_input_bytes: 256 << 10,
    max_staged_bytes: 16 << 10,
    max_conflicts: 8,
    max_conflict_name_bytes: 1024,
};

#[derive(Default)]
struct Fixture {
    objects: BTreeMap<ContentId, Vec<u8>>,
}

impl Fixture {
    fn directory(&mut self, entries: &[(&str, DirectoryTarget)]) -> ContentId {
        let entries = entries
            .iter()
            .map(|&(key, target)| DirectoryEntry::new(key.into(), key.into(), target).unwrap())
            .collect();
        let bytes = ProjectDirectory::new(entries, 8, 256)
            .unwrap()
            .encode_native_object(LIMITS.encoding)
            .unwrap();
        let id = ContentId::hash(&bytes);
        self.objects.insert(id, bytes);
        id
    }

    fn root(
        &mut self,
        source: &[(&str, DirectoryTarget)],
        left: &[(&str, DirectoryTarget)],
        right: &[(&str, DirectoryTarget)],
    ) -> ContentId {
        let source = self.directory(source);
        let left = self.directory(left);
        let right = self.directory(right);
        self.directory(&[
            ("source", DirectoryTarget::Directory(source)),
            ("left", DirectoryTarget::Directory(left)),
            ("right", DirectoryTarget::Directory(right)),
        ])
    }

    fn load(&self, id: ContentId, cap: usize) -> Result<Vec<u8>> {
        let bytes = self.objects.get(&id).ok_or(Error::Missing(id))?;
        assert!(bytes.len() <= cap);
        Ok(bytes.clone())
    }

    fn artifact_at(&self, candidate: &DirectoryPathUpdate, keys: &[&str]) -> Option<ContentId> {
        let load = |id| {
            let bytes = candidate
                .objects
                .iter()
                .find(|(staged, _)| *staged == id)
                .map(|(_, bytes)| bytes)
                .or_else(|| self.objects.get(&id))
                .ok_or(Error::Missing(id))?;
            ProjectDirectory::decode_native_object(bytes, LIMITS.encoding)
        };
        load(candidate.root)
            .unwrap()
            .resolve_artifact(keys, LIMITS.max_depth + 1, load)
            .unwrap()
    }
}

fn artifact(value: &[u8]) -> DirectoryTarget {
    DirectoryTarget::Artifact(ContentId::hash(value))
}

#[test]
fn cross_directory_competing_moves_resolve_as_one_conflict() {
    let mut fixture = Fixture::default();
    let original = artifact(b"original descriptor");
    let source_note = artifact(b"source note");
    let left_note = artifact(b"retained left note");
    let right_note = artifact(b"new right note");
    let base = fixture.root(&[("model", original)], &[("readme", left_note)], &[]);
    let ours = fixture.root(
        &[("notes", source_note)],
        &[("first", original), ("readme", left_note)],
        &[],
    );
    let theirs = fixture.root(
        &[],
        &[("readme", left_note)],
        &[("second", original), ("notes", right_note)],
    );

    let plan = ProjectDirectory::merge_native_trees(base, ours, theirs, LIMITS, |id, cap| {
        fixture.load(id, cap)
    })
    .unwrap();
    let DirectoryTreeMerge::Conflicts(conflicts) = plan else {
        panic!("competing moves must require a choice");
    };
    assert_eq!(conflicts.len(), 1);
    let conflict = &conflicts[0];
    assert_eq!(conflict.path, ["source", "model"]);
    assert_eq!(conflict.ours_path.as_deref().unwrap(), ["left", "first"]);
    assert_eq!(
        conflict.theirs_path.as_deref().unwrap(),
        ["right", "second"]
    );
    assert_eq!(conflict.base.as_ref().unwrap().target(), original);
    assert_eq!(conflict.ours.as_ref().unwrap().target(), original);
    assert_eq!(conflict.theirs.as_ref().unwrap().target(), original);

    let locations = [["source", "model"], ["left", "first"], ["right", "second"]];
    for (selected, choice) in [
        DirectoryChoice::Base,
        DirectoryChoice::Ours,
        DirectoryChoice::Theirs,
    ]
    .into_iter()
    .enumerate()
    {
        let choices = BTreeMap::from([(vec!["source".into(), "model".into()], choice)]);
        let plan = ProjectDirectory::resolve_native_trees(
            base,
            ours,
            theirs,
            LIMITS,
            &choices,
            |id, cap| fixture.load(id, cap),
        )
        .unwrap();
        let DirectoryTreeMerge::Candidate(candidate) = plan else {
            panic!("the exact move choice must resolve the conflict");
        };
        for (index, location) in locations.iter().enumerate() {
            assert_eq!(
                fixture.artifact_at(&candidate, location),
                (index == selected).then(|| ContentId::hash(b"original descriptor")),
            );
        }
        assert_eq!(
            fixture.artifact_at(&candidate, &["source", "notes"]),
            Some(ContentId::hash(b"source note"))
        );
        assert_eq!(
            fixture.artifact_at(&candidate, &["left", "readme"]),
            Some(ContentId::hash(b"retained left note"))
        );
        assert_eq!(
            fixture.artifact_at(&candidate, &["right", "notes"]),
            Some(ContentId::hash(b"new right note"))
        );
    }
}

#[test]
fn cross_directory_move_does_not_consume_an_unrelated_destination() {
    let mut fixture = Fixture::default();
    let original = artifact(b"original descriptor");
    let unrelated = artifact(b"unrelated addition");
    let base = fixture.root(&[("model", original)], &[], &[]);
    let ours = fixture.root(&[], &[("first", original)], &[]);
    let theirs = fixture.root(&[], &[("first", unrelated)], &[("second", original)]);
    let choices = BTreeMap::from([(vec!["source".into(), "model".into()], DirectoryChoice::Ours)]);
    assert!(
        ProjectDirectory::resolve_native_trees(base, ours, theirs, LIMITS, &choices, |id, cap| {
            fixture.load(id, cap)
        },)
        .is_err()
    );
}

#[test]
fn move_against_delete_or_edit_honors_the_incoming_choice() {
    let mut fixture = Fixture::default();
    let original = artifact(b"original");
    let base = fixture.root(&[("model", original)], &[], &[]);
    let ours = fixture.root(&[], &[("moved", original)], &[]);
    let deleted = fixture.root(&[], &[], &[]);
    let edited = fixture.root(&[("model", artifact(b"edited"))], &[], &[]);
    let choices = BTreeMap::from([(
        vec!["source".into(), "model".into()],
        DirectoryChoice::Theirs,
    )]);
    for branch in [deleted, edited] {
        let plan = ProjectDirectory::resolve_native_trees(
            base,
            ours,
            branch,
            LIMITS,
            &choices,
            |id, cap| fixture.load(id, cap),
        )
        .unwrap();
        let DirectoryTreeMerge::Candidate(candidate) = plan else {
            panic!("expected a resolved move")
        };
        assert_eq!(candidate.root, branch);
        assert!(candidate.objects.is_empty());
    }
}
