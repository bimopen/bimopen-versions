// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fixed transfer framing is separate from verification of a native archive.
use super::*;
fn fixture() -> Manifest {
    Manifest {
        project: ProjectId::from_bytes([1; 16]),
        exchange_profile: 1,
        backup_profile: 1,
        checksum: ContentId::from_bytes([2; 32]),
        backup_snapshot: ContentId::from_bytes([3; 32]),
        total_bytes: 80,
        chunks: vec![
            Chunk {
                kind: ChunkKind::Prefix,
                offset: 0,
                length: 16,
                hash: ContentId::from_bytes([4; 32]),
                object: None,
            },
            Chunk {
                kind: ChunkKind::Trailer,
                offset: 16,
                length: 64,
                hash: ContentId::from_bytes([5; 32]),
                object: None,
            },
        ],
    }
}
#[test]
fn exact_canonical_manifest_vector_and_cached_identity_cover_all_profiles() {
    let mut m = fixture();
    let bytes = m.encode(Limits::default()).unwrap();
    assert_eq!(bytes.len(), 270);
    assert_eq!(&bytes[..8], b"GBTMAN01");
    assert_eq!(&bytes[98..106], &2u64.to_be_bytes());
    assert_eq!(bytes[106], 0);
    assert_eq!(bytes[188], 5);
    assert_eq!(m.id(Limits::default()).unwrap(), ContentId::hash(&bytes));
    // Independently framed bytes:106-byte header and two82-byte descriptors.
    assert_eq!(
        ContentId::hash(&bytes).to_string(),
        "2bb605a92b7e19655746222176443e1424e73bf6705816188901281cc5cf0c09"
    );
    for (exchange, backup) in [(1, 1), (2, 5), (3, 6)] {
        m.exchange_profile = exchange;
        m.backup_profile = backup;
        let bytes = m.encode(Limits::default()).unwrap();
        assert_eq!(Manifest::decode(&bytes, Limits::default()).unwrap(), m);
        assert_eq!(m.id(Limits::default()).unwrap(), ContentId::hash(&bytes));
    }
}
#[test]
fn exact_framing_caps_accept_and_each_smaller_allowance_refuses() {
    let m = fixture();
    let exact = Limits {
        max_manifest_bytes: 270,
        max_chunks: 2,
        max_chunk_bytes: 64,
        max_bundle_bytes: 80,
        ..Limits::default()
    };
    let bytes = m.encode(exact).unwrap();
    assert_eq!(Manifest::decode(&bytes, exact).unwrap(), m);
    for which in 0..5 {
        let mut low = exact;
        match which {
            0 => low.max_manifest_bytes -= 1,
            1 => low.max_chunks -= 1,
            2 => low.max_chunk_bytes -= 1,
            3 => low.max_bundle_bytes -= 1,
            _ => low.max_duration = std::time::Duration::ZERO,
        }
        assert!(m.encode(low).is_err(), "encode cap{which}");
        assert!(Manifest::decode(&bytes, low).is_err(), "decode cap{which}");
    }
}
#[test]
fn hostile_manifest_never_accepts_gaps_flags_unknown_profiles_or_hostile_counts() {
    let bytes = fixture().encode(Limits::default()).unwrap();
    for len in 0..bytes.len() {
        assert!(Manifest::decode(&bytes[..len], Limits::default()).is_err());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(Manifest::decode(&trailing, Limits::default()).is_err());
    for (at, value) in [
        (0, 255),
        (24, 4),
        (25, 4),
        (106, 255),
        (155, 2),
        (156, 1),
        (188, 0),
    ] {
        let mut changed = bytes.clone();
        changed[at] = value;
        assert!(
            Manifest::decode(&changed, Limits::default()).is_err(),
            "offset{at}"
        );
    }
    let mut overflow = bytes.clone();
    overflow[98..106].copy_from_slice(&u64::MAX.to_be_bytes());
    assert!(Manifest::decode(&overflow, Limits::default()).is_err());
    let mut gap = bytes.clone();
    gap[189..197].copy_from_slice(&17u64.to_be_bytes());
    assert!(Manifest::decode(&gap, Limits::default()).is_err());
    let mut incomplete = bytes;
    incomplete[90..98].copy_from_slice(&81u64.to_be_bytes());
    assert!(Manifest::decode(&incomplete, Limits::default()).is_err());
}
