// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use std::rc::Rc;

#[derive(Default)]
struct Index {
    sources: BTreeMap<ContentId, Vec<Location>>,
    arrivals: BTreeMap<ContentId, Vec<Location>>,
}

struct Location {
    parent: Rc<[String]>,
    entries: [Option<DirectoryEntry>; 3],
}

impl Location {
    fn path(&self, side: usize) -> Vec<String> {
        let mut path = self.parent.to_vec();
        path.push(
            self.entries[side]
                .as_ref()
                .expect("indexed entry")
                .key()
                .into(),
        );
        path
    }
}

impl<F: FnMut(ContentId, usize) -> Result<Vec<u8>>> Planner<'_, F> {
    // A selected subtree can hide a destination from a source in another
    // folder. Inspect changed edges before taking any subtree shortcuts.
    pub(super) fn plan_moves(&mut self, trees: [&ProjectDirectory; 3]) -> Result<()> {
        let mut index = Index::default();
        self.index_moves(trees, &mut Vec::new(), &mut index)?;
        for (id, sources) in index.sources {
            let Some(destinations) = index.arrivals.get(&id) else {
                continue;
            };
            if !destinations.iter().any(|d| d.parent != sources[0].parent) && sources.len() == 1 {
                continue;
            }
            let [source] = sources.as_slice() else {
                return Err(Error::Invalid(
                    "ambiguous cross-directory move source".into(),
                ));
            };
            let original = source.path(0);
            let mut locations = [
                Some(source),
                source.entries[1].as_ref().map(|_| source),
                source.entries[2].as_ref().map(|_| source),
            ];
            for destination in destinations {
                if destination.parent == source.parent
                    && destination.entries[0].as_ref() == source.entries[0].as_ref()
                {
                    continue;
                }
                let side = match &destination.entries {
                    [None, Some(_), None] => 1,
                    [None, None, Some(_)] => 2,
                    _ => {
                        return Err(Error::Invalid(
                            "cross-directory move destination collision".into(),
                        ));
                    }
                };
                if locations[side].replace(destination).is_some() {
                    return Err(Error::Invalid(
                        "ambiguous cross-directory move destination".into(),
                    ));
                }
            }
            let alternatives = std::array::from_fn::<_, 3, _>(|side| {
                locations[side].and_then(|loc| loc.entries[side].as_ref())
            });
            if alternatives
                .iter()
                .flatten()
                .any(|e| !matches!(e.target(), DirectoryTarget::Artifact(_)))
            {
                return Err(Error::Invalid(
                    "cross-directory move overlaps directory replacement".into(),
                ));
            }
            let selected = match self.choices.get(&original) {
                Some(DirectoryChoice::Base) => 0,
                Some(DirectoryChoice::Ours) => 1,
                Some(DirectoryChoice::Theirs) => 2,
                None => {
                    self.conflict(&original, alternatives[0], alternatives[1], alternatives[2])?;
                    let row = self.conflicts.last_mut().expect("recorded conflict");
                    row.ours_path = locations[1].map(|loc| loc.path(1));
                    row.theirs_path = locations[2].map(|loc| loc.path(2));
                    for key in row.ours_path.iter().chain(&row.theirs_path).flatten() {
                        self.remaining_conflict_name_bytes = self
                            .remaining_conflict_name_bytes
                            .checked_sub(key.len())
                            .ok_or(Error::Limit("project directory conflict name bytes"))?;
                    }
                    // Suppress the ordinary delete/edit conflict on this key.
                    0
                }
            };
            if self.choices.contains_key(&original) {
                self.used_choices += 1;
            }
            let chosen = locations[selected].map(|loc| loc.path(selected));
            for (side, location) in locations.iter().enumerate() {
                let Some(location) = location else { continue };
                if side != 0 && std::ptr::eq(*location, source) {
                    continue;
                }
                let path = location.path(side);
                let entry = if chosen.as_ref() == Some(&path) {
                    alternatives[selected].cloned()
                } else {
                    None
                };
                if self.moves.insert(path, entry).is_some() {
                    return Err(Error::Invalid("overlapping cross-directory moves".into()));
                }
            }
        }
        Ok(())
    }

    fn index_moves(
        &mut self,
        trees: [&ProjectDirectory; 3],
        path: &mut Vec<String>,
        index: &mut Index,
    ) -> Result<()> {
        let [base, ours, theirs] = trees;
        let parent: Rc<[String]> = Rc::from(path.as_slice());
        for (key, _) in base.merge_changes(ours, theirs) {
            let entries = trees.map(|tree| tree.get(key));
            let [old, left, right] = entries;
            let targets = entries.map(|entry| entry.map(DirectoryEntry::target));
            let location = || Location {
                parent: parent.clone(),
                entries: entries.map(|entry| entry.cloned()),
            };
            if let Some(DirectoryTarget::Artifact(id)) = targets[0]
                && old != left
                && old != right
                && (left.is_none() || right.is_none())
            {
                index
                    .sources
                    .entry(self.identity(id)?)
                    .or_default()
                    .push(location());
            }
            if left != right {
                for target in &targets[1..] {
                    if let Some(DirectoryTarget::Artifact(id)) = target
                        && *target != targets[0]
                    {
                        index
                            .arrivals
                            .entry(self.identity(*id)?)
                            .or_default()
                            .push(location());
                    }
                }
            }
            let children = targets.map(|target| match target {
                Some(DirectoryTarget::Directory(id)) => Some(id),
                _ => None,
            });
            if children[0] == children[1] && children[1] == children[2] {
                continue;
            }
            if path.len() >= self.limits.max_depth.min(64) {
                return Err(Error::Limit("project directory merge depth"));
            }
            let [base, ours, theirs] = children.map(|id| match id {
                Some(id) => self.read(id),
                None => Ok(ProjectDirectory {
                    entries: Vec::new(),
                }),
            });
            path.push(key.into());
            self.index_moves([&base?, &ours?, &theirs?], path, index)?;
            path.pop();
        }
        Ok(())
    }
}
