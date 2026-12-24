// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic reference-shaped native bytes, independent of the reference catalog.
use bimv_bimopen::{NativeSnapshot, RecordKey};
use serde::Serialize;
use std::collections::BTreeMap;

pub const RESOURCE_BYTES: usize = 1 << 20;
pub const RESOURCE_KEY: &[u8] = &[255, 0, 128];
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Baseline,
    HotRaw,
    OutgoingHost,
    Placement,
    WrongKind,
    Deleted,
}
impl State {
    pub const ALL: [Self; 6] = [
        Self::Baseline,
        Self::HotRaw,
        Self::OutgoingHost,
        Self::Placement,
        Self::WrongKind,
        Self::Deleted,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::HotRaw => "hot_raw",
            Self::OutgoingHost => "outgoing_host",
            Self::Placement => "placement",
            Self::WrongKind => "wrong_kind",
            Self::Deleted => "deleted",
        }
    }
    pub fn moved_host(self) -> bool {
        !matches!(self, Self::Baseline | Self::HotRaw)
    }
}
pub fn walls(n: u64) -> u64 {
    (n - 4) / 2
}
pub fn first_opening(n: u64) -> u64 {
    walls(n) + 5
}
pub fn edges(n: u64) -> u64 {
    5 * walls(n) + 3
}
pub fn saved(n: u64, state: State) -> u64 {
    n - u64::from(state == State::Deleted)
}
pub fn rows(n: u64, state: State) -> u64 {
    saved(n, state) + 4
}
pub fn kind(id: u64, n: u64, state: State) -> &'static str {
    match id {
        1 if matches!(state, State::WrongKind | State::Deleted) => "DraftingView",
        1 | 2 => "Level",
        3 => "WallType",
        4 => "OpeningType",
        _ if id <= walls(n) + 4 => "Wall",
        _ => "Opening",
    }
}
pub fn node_key(id: u64, state: State) -> Option<RecordKey> {
    Some(match id {
        1 if state == State::Deleted => return None,
        1 if matches!(state, State::Placement | State::WrongKind) => RecordKey::View(1),
        3 | 4 => RecordKey::Type(id),
        _ => RecordKey::Element(id),
    })
}
fn string(bytes: &mut Vec<u8>, value: &str) {
    assert!(value.len() < 32);
    bytes.push(0xa0 | value.len() as u8);
    bytes.extend(value.as_bytes());
}
fn uint(bytes: &mut Vec<u8>, value: u64) {
    bytes.push(0xcf);
    bytes.extend(value.to_be_bytes());
}
fn field(bytes: &mut Vec<u8>, name: &str, value: u64) {
    string(bytes, name);
    uint(bytes, value);
}
pub fn element(id: u64, n: u64, state: State) -> Vec<u8> {
    let kind = kind(id, n, state);
    let mut bytes = vec![
        1,
        match kind {
            "Wall" => 0x86,
            "Opening" => 0x85,
            _ => 0x83,
        },
    ];
    field(&mut bytes, "id", id);
    string(&mut bytes, "element");
    string(&mut bytes, kind);
    field(
        &mut bytes,
        "ordinary_integer",
        (id ^ 0xa5a5_5a5a) ^ u64::from(id == 1 && state != State::Baseline),
    );
    match kind {
        "Wall" => {
            field(&mut bytes, "wall_type", 3);
            field(&mut bytes, "base_level", 1);
            string(&mut bytes, "top");
            bytes.push(0x81);
            string(&mut bytes, "Level");
            bytes.push(0x82);
            field(&mut bytes, "level", 2);
            field(&mut bytes, "offset", 0);
        }
        "Opening" => {
            field(&mut bytes, "opening_type", 4);
            field(
                &mut bytes,
                "host",
                if id == first_opening(n) && state.moved_host() {
                    6
                } else {
                    id - walls(n)
                },
            );
        }
        _ => {}
    }
    bytes
}
pub fn header(n: u64) -> Vec<u8> {
    let mut bytes = vec![0x83];
    string(&mut bytes, "format");
    string(&mut bytes, "bimopen");
    field(&mut bytes, "version", 1);
    string(&mut bytes, "pinned");
    bytes.push(0x93);
    for id in [5, 5, n] {
        uint(&mut bytes, id);
    }
    bytes
}
pub fn snapshot(n: u64) -> NativeSnapshot {
    assert!(n >= 8 && n.is_multiple_of(2));
    let mut records: BTreeMap<_, _> = [
        (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
        (
            RecordKey::Meta("version".into()),
            2u32.to_le_bytes().to_vec(),
        ),
        (RecordKey::Meta("header".into()), header(n)),
        (
            RecordKey::Blob(RESOURCE_KEY.to_vec()),
            vec![0xc1; RESOURCE_BYTES],
        ),
    ]
    .into();
    for id in 1..=n {
        records.insert(
            node_key(id, State::Baseline).unwrap(),
            element(id, n, State::Baseline),
        );
    }
    NativeSnapshot { records }
}
pub fn dependent_count(target: u64, n: u64, state: State) -> usize {
    match target {
        1..=4 => walls(n) as usize,
        5 => {
            if state.moved_host() {
                2
            } else {
                3
            }
        }
        6 if state.moved_host() => 2,
        _ if (6..=walls(n) + 4).contains(&target) || target == n => 1,
        _ => 0,
    }
}
pub struct ExpectedEdge {
    pub source: RecordKey,
    pub path: &'static str,
    pub target: u64,
    pub expected: &'static [&'static str],
    pub ordinal: usize,
}
pub struct ExpectedEdges {
    n: u64,
    state: State,
    target: u64,
    source: u64,
    step: u8,
}
impl ExpectedEdges {
    pub fn new(n: u64, state: State) -> Self {
        Self {
            n,
            state,
            target: 1,
            source: 5,
            step: 0,
        }
    }
}
impl Iterator for ExpectedEdges {
    type Item = ExpectedEdge;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let t = self.target;
            if t > self.n {
                return None;
            }
            if t <= 4 {
                let end = if t == 4 { self.n } else { walls(self.n) + 4 };
                if self.source <= end {
                    let source = self.source;
                    self.source += 1;
                    let (path, expected, ordinal): (&str, &[&str], usize) = match t {
                        1 => ("base_level", &["Level"], 1),
                        2 => ("top.Level.level", &["Level"], 2),
                        3 => ("wall_type", &["WallType"], 0),
                        _ => ("opening_type", &["OpeningType"], 0),
                    };
                    return Some(ExpectedEdge {
                        source: RecordKey::Element(source),
                        path,
                        target: t,
                        expected,
                        ordinal,
                    });
                }
            } else if t <= walls(self.n) + 4 {
                if t == 5 && self.step < 2 {
                    let ordinal = self.step as usize;
                    self.step += 1;
                    return Some(ExpectedEdge {
                        source: RecordKey::Meta("header".into()),
                        path: "pinned[]",
                        target: t,
                        expected: &[],
                        ordinal,
                    });
                }
                if t == 6 && self.state.moved_host() && self.step == 0 {
                    self.step = 1;
                    return Some(ExpectedEdge {
                        source: RecordKey::Element(first_opening(self.n)),
                        path: "host",
                        target: t,
                        expected: &["Wall"],
                        ordinal: 1,
                    });
                }
                let regular = if t == 5 {
                    self.step == 2 && !self.state.moved_host()
                } else {
                    self.step < 2
                };
                if regular {
                    self.step = 2 + (t == 5) as u8;
                    return Some(ExpectedEdge {
                        source: RecordKey::Element(t + walls(self.n)),
                        path: "host",
                        target: t,
                        expected: &["Wall"],
                        ordinal: 1,
                    });
                }
            } else if t == self.n && self.step == 0 {
                self.step = 1;
                return Some(ExpectedEdge {
                    source: RecordKey::Meta("header".into()),
                    path: "pinned[]",
                    target: t,
                    expected: &[],
                    ordinal: 2,
                });
            }
            self.target += 1;
            self.step = 0;
            self.source = if self.target == 4 {
                first_opening(self.n)
            } else {
                5
            };
        }
    }
}
