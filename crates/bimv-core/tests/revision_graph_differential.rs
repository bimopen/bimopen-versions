// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Differential graph checks against original generated parent indices. The
//! reference never decodes revisions or calls production graph algorithms.
use bimv_core::{
    ContentId, Error, ProjectId, Result,
    revision_graph::{self, GraphLimits, RevisionStore},
};
use std::{collections::BTreeMap, time::Duration};

const VERTICES: usize = 24;

struct ImmutableStore {
    rows: BTreeMap<ContentId, Vec<u8>>,
    copied: usize,
}
impl RevisionStore for ImmutableStore {
    fn read_revision(&mut self, id: ContentId, max_bytes: usize) -> Result<Vec<u8>> {
        let bytes = self.rows.get(&id).ok_or(Error::Missing(id))?;
        if bytes.len() > max_bytes {
            return Err(Error::Limit("differential provider bytes"));
        }
        self.copied += 1;
        Ok(bytes.clone())
    }
    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}
struct Fixture {
    store: ImmutableStore,
    ids: Vec<ContentId>,
    parents: Vec<Vec<usize>>,
    closure: Vec<u32>,
}
fn project() -> ProjectId {
    ProjectId::from_bytes([61; 16])
}
fn random(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}
fn fixture(seed: u64) -> Fixture {
    let mut state = seed + 1;
    let mut rows = BTreeMap::new();
    let mut ids: Vec<ContentId> = Vec::new();
    let mut parents = Vec::new();
    let mut closure = Vec::new();
    for index in 0..VERTICES {
        // Every seed includes disconnected roots, redundant edges, two
        // criss-cross tips and a maximum-eight-parent merge, plus random joins.
        let mut edges = match index {
            0 | 1 | 7 => Vec::new(),
            2 | 3 => vec![0],
            4 => vec![2, 3],
            5 => vec![3, 2],
            6 => vec![4, 5, 0],
            23 => (0..8).collect(),
            _ => {
                let count = (random(&mut state) % (index.min(8) + 1) as u64) as usize;
                let mut result = Vec::new();
                while result.len() < count {
                    let parent = (random(&mut state) % index as u64) as usize;
                    if !result.contains(&parent) {
                        result.push(parent);
                    }
                }
                result
            }
        };
        if edges.len() > 1 {
            edges[1..].sort_unstable_by_key(|parent| ids[*parent]);
        }
        // Independent byte framing creates valid fixtures without relying on a
        // production decoder/encoder to construct the reference parent graph.
        let mut bytes = b"GB\x01".to_vec();
        bytes.push(if edges.len() > 1 { 3 } else { 2 });
        if edges.len() > 1 {
            bytes.extend(2u16.to_be_bytes());
        }
        bytes.extend(project().as_bytes());
        bytes.extend(((seed as u128) * VERTICES as u128 + index as u128).to_be_bytes());
        if edges.len() > 1 {
            bytes.push(edges.len() as u8);
            for parent in &edges {
                bytes.extend(ids[*parent].as_bytes());
            }
        } else {
            bytes.push(u8::from(!edges.is_empty()));
            if let Some(parent) = edges.first() {
                bytes.extend(ids[*parent].as_bytes());
            }
        }
        bytes.push(0); // No model root: these are graph fixtures only.
        bytes.extend([0; 32]); // Opaque request fingerprint.
        bytes.extend(0u64.to_be_bytes()); // Empty message.
        let id = ContentId::hash(&bytes);
        assert!(rows.insert(id, bytes).is_none());
        let mut ancestors = 1u32 << index;
        for parent in &edges {
            ancestors |= closure[*parent];
        }
        ids.push(id);
        parents.push(edges);
        closure.push(ancestors);
    }
    Fixture {
        store: ImmutableStore { rows, copied: 0 },
        ids,
        parents,
        closure,
    }
}
fn reference_bases(fixture: &Fixture, a: usize, b: usize) -> Vec<ContentId> {
    let common = fixture.closure[a] & fixture.closure[b];
    let mut result = Vec::new();
    for candidate in 0..VERTICES {
        if common & (1 << candidate) == 0 {
            continue;
        }
        let has_common_descendant = (0..VERTICES).any(|descendant| {
            descendant != candidate
                && common & (1 << descendant) != 0
                && fixture.closure[descendant] & (1 << candidate) != 0
        });
        if !has_common_descendant {
            result.push(fixture.ids[candidate]);
        }
    }
    result.sort_unstable();
    result
}
fn reference_topological(fixture: &Fixture) -> Vec<ContentId> {
    let mut remaining = (1u32 << VERTICES) - 1;
    let mut result = Vec::new();
    while remaining != 0 {
        let next = (0..VERTICES)
            .filter(|candidate| {
                remaining & (1 << candidate) != 0
                    && !(0..VERTICES).any(|child| {
                        remaining & (1 << child) != 0 && fixture.parents[child].contains(candidate)
                    })
            })
            .min_by_key(|index| fixture.ids[*index])
            .expect("generated parent indices always form a DAG");
        remaining &= !(1 << next);
        result.push(fixture.ids[next]);
    }
    result
}
#[test]
fn generated_dags_match_independent_all_pair_closure_and_all_maximal_bases() {
    for seed in 0..32 {
        let mut fixture = fixture(seed);
        let limits = GraphLimits::default();
        let expected_topological = reference_topological(&fixture);
        let result =
            revision_graph::topological_log(&mut fixture.store, project(), &fixture.ids, limits)
                .unwrap();
        assert_eq!(result.value, expected_topological, "seed {seed}");
        assert_eq!(result.report.revisions, VERTICES);
        assert_eq!(
            result.report.edges,
            fixture.parents.iter().map(Vec::len).sum::<usize>()
        );
        let mut reversed = fixture.ids.clone();
        reversed.reverse();
        reversed.extend_from_slice(&fixture.ids[..3]);
        assert_eq!(
            revision_graph::topological_log(&mut fixture.store, project(), &reversed, limits)
                .unwrap()
                .value,
            expected_topological,
            "tip ordering and repetition must not change the complete log"
        );
        for a in 0..VERTICES {
            let mut expected_first = Vec::new();
            let mut next = Some(a);
            while let Some(index) = next {
                expected_first.push(fixture.ids[index]);
                next = fixture.parents[index].first().copied();
            }
            assert_eq!(
                revision_graph::first_parent_log(
                    &mut fixture.store,
                    project(),
                    fixture.ids[a],
                    limits
                )
                .unwrap()
                .value,
                expected_first,
                "first-parent seed {seed}, vertex {a}"
            );
            for b in 0..VERTICES {
                let left = fixture.closure[a];
                let right = fixture.closure[b];
                let distance = revision_graph::revision_distance(
                    &mut fixture.store,
                    project(),
                    fixture.ids[a],
                    fixture.ids[b],
                    limits,
                )
                .unwrap();
                assert_eq!(
                    distance.value.left_only,
                    (left & !right).count_ones() as usize
                );
                assert_eq!(
                    distance.value.right_only,
                    (right & !left).count_ones() as usize
                );
                assert_eq!(distance.value.shared, (left & right).count_ones() as usize);
                assert_eq!(
                    distance.report.revisions,
                    (left | right).count_ones() as usize
                );

                let expected_ancestor = fixture.closure[b] & (1 << a) != 0;
                let expected_bases = reference_bases(&fixture, a, b);
                assert_eq!(
                    revision_graph::is_ancestor(
                        &mut fixture.store,
                        project(),
                        fixture.ids[a],
                        fixture.ids[b],
                        limits,
                    )
                    .unwrap()
                    .value,
                    expected_ancestor,
                    "ancestry seed {seed}, pair {a}/{b}"
                );
                assert_eq!(
                    revision_graph::merge_bases(
                        &mut fixture.store,
                        project(),
                        fixture.ids[a],
                        fixture.ids[b],
                        limits,
                    )
                    .unwrap()
                    .value,
                    expected_bases,
                    "merge bases seed {seed}, pair {a}/{b}"
                );
            }
        }
        // The deliberately criss-cross tips have both incomparable bases.
        assert_eq!(reference_bases(&fixture, 4, 5).len(), 2);
    }
}
#[test]
fn immutable_provider_refuses_oversized_return_before_copying() {
    let mut fixture = fixture(0);
    let original = fixture.store.rows.clone();
    let limits = GraphLimits {
        max_revision_bytes: 1,
        ..Default::default()
    };
    assert!(matches!(
        revision_graph::first_parent_log(&mut fixture.store, project(), fixture.ids[0], limits),
        Err(Error::Limit(_))
    ));
    assert_eq!(fixture.store.copied, 0);
    assert_eq!(fixture.store.rows, original);
}
