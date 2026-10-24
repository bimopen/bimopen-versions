// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Complete streaming fixture checks, without a second graph or native payload map.
use super::fixture::{self, State};
use gitb_bimopen::{
    AdapterLimits, Error, RecordKey,
    reference_index::{IndexDependents, ReferenceIndex},
};
use gitb_core::{ContentId, ElementId, RecordReadLimits, Repository};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, mem::size_of};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn checked(condition: bool, label: &'static str) -> gitb_bimopen::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Error::Invalid(label))
    }
}
fn framed(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}
fn key(hash: &mut Sha256, key: &RecordKey) {
    match key {
        RecordKey::Meta(name) => {
            hash.update([0]);
            framed(hash, name.as_bytes());
        }
        RecordKey::Element(id) => {
            hash.update([1]);
            framed(hash, &id.to_be_bytes());
        }
        RecordKey::Type(id) => {
            hash.update([2]);
            framed(hash, &id.to_be_bytes());
        }
        RecordKey::View(id) => {
            hash.update([3]);
            framed(hash, &id.to_be_bytes());
        }
        RecordKey::Blob(bytes) => {
            hash.update([4]);
            framed(hash, bytes);
        }
        _ => panic!("outside synthetic fixture namespaces"),
    }
}
fn digest(hash: Sha256) -> ContentId {
    ContentId::from_bytes(hash.finalize().into())
}
pub fn verify_index(index: &ReferenceIndex, n: u64, state: State) -> Result<Value> {
    let summary = index.summary();
    checked(
        summary.profile == gitb_bimopen::references::REFERENCE_PROFILE,
        "index oracle reference profile",
    )?;
    let saved = fixture::saved(n, state);
    let edges = fixture::edges(n);
    checked(
        summary.records as u64 == fixture::rows(n, state)
            && summary.elements as u64 == saved
            && summary.edges as u64 == edges,
        "index oracle counts",
    )?;
    checked(
        summary.missing_targets as u64
            == if state == State::Deleted {
                fixture::walls(n)
            } else {
                0
            },
        "index oracle missing targets",
    )?;
    checked(
        summary.unexpected_target_kinds as u64
            == if state == State::WrongKind {
                fixture::walls(n)
            } else {
                0
            },
        "index oracle wrong kinds",
    )?;
    checked(
        summary.unsupported_records as u64 == saved + 2
            && summary.unsupported_observations as u64 == saved + 3,
        "index oracle unsupported observations",
    )?;
    checked(
        !summary.complete_reference_coverage && !summary.semantically_validated,
        "index oracle partial scope",
    )?;
    let mut nodes = Sha256::new();
    nodes.update(b"gitb/reference-index-scale/nodes/v1\0");
    let mut count = 0;
    let mut next = if state == State::Deleted { 2 } else { 1 };
    index.visit_nodes(&mut |node| {
        checked(node.id == next, "index oracle node ordering")?;
        checked(
            Some(&node.key) == fixture::node_key(next, state).as_ref(),
            "index oracle namespace",
        )?;
        let expected = fixture::kind(next, n, state);
        checked(node.kind.as_deref() == Some(expected), "index oracle kind")?;
        nodes.update(next.to_be_bytes());
        key(&mut nodes, &node.key);
        framed(&mut nodes, expected.as_bytes());
        count += 1;
        next += 1;
        Ok(())
    })?;
    checked(
        count == saved && next == n + 1,
        "index oracle complete nodes",
    )?;
    let mut edge_hash = Sha256::new();
    edge_hash.update(b"gitb/reference-index-scale/edges/v1\0");
    let mut expected = fixture::ExpectedEdges::new(n, state);
    let mut edge_count = 0;
    index.visit_edges(&mut |edge| {
        let e = expected
            .next()
            .ok_or(Error::Invalid("extra indexed occurrence"))?;
        checked(
            edge.source == e.source
                && edge.path == e.path
                && edge.target == e.target
                && edge.expected_kinds == e.expected,
            "index oracle occurrence",
        )?;
        edge_hash.update(edge.target.to_be_bytes());
        key(&mut edge_hash, &edge.source);
        edge_hash.update((e.ordinal as u64).to_be_bytes());
        framed(&mut edge_hash, edge.path.as_bytes());
        edge_hash.update((edge.expected_kinds.len() as u64).to_be_bytes());
        for kind in edge.expected_kinds {
            framed(&mut edge_hash, kind.as_bytes());
        }
        edge_count += 1;
        Ok(())
    })?;
    checked(
        edge_count == edges && expected.next().is_none(),
        "index oracle complete edges",
    )?;
    let mut reverse = Sha256::new();
    reverse.update(b"gitb/reference-index-scale/reverse/v1\0");
    for target in 1..=n + 1 {
        let query = index.dependents(target, 0, size_of::<IndexDependents>())?;
        let expected = fixture::dependent_count(target, n, state);
        checked(
            query.total == expected
                && query.samples.is_empty()
                && query.truncated == (expected > 0),
            "index oracle all reverse counts",
        )?;
        checked(
            !query.complete_reference_coverage && !query.semantically_validated,
            "index oracle query partial scope",
        )?;
        reverse.update(target.to_be_bytes());
        reverse.update((query.total as u64).to_be_bytes());
    }
    Ok(
        json!({"state":state.label(),"nodes":count,"edges":edge_count,"reverse_ids_checked":n+1,
        "ordered_node_sha256":digest(nodes),"ordered_occurrence_sha256":digest(edge_hash),"all_reverse_counts_sha256":digest(reverse),
        "complete_reference_coverage":false,"semantically_validated":false}),
    )
}
fn id(hash: Sha256) -> ElementId {
    let bytes = hash.finalize();
    ElementId::from_bytes(bytes[..16].try_into().expect("fixed digest"))
}
fn add_digest(sum: &mut [u8; 32], hash: [u8; 32]) {
    let mut carry = 0u16;
    for i in (0..32).rev() {
        let total = sum[i] as u16 + hash[i] as u16 + carry;
        sum[i] = total as u8;
        carry = total >> 8;
    }
}
/// Exact raw row checks use one core pinned full traversal. Canonical projected
/// IDs exclude duplicate native keys; membership in the finite expected key set
/// plus the exact cardinality proves complete expected raw coverage. The bag sum
/// records diagnostic evidence only, not a membership or authentication proof.
pub fn verify_payload(
    repository: &Repository,
    revision: ContentId,
    n: u64,
    state: State,
    limits: AdapterLimits,
) -> Result<Value> {
    const MANIFEST: &[u8] = b"gitb/bimopen-native-records/v1\0native=2\0identity=local-u64-v1\0";
    let mut manifest_hash = Sha256::new();
    manifest_hash.update(b"gitb/bimopen-manifest-id/v1\0");
    let manifest_id = id(manifest_hash);
    let mut manifest = MANIFEST.to_vec();
    manifest.extend(repository.project().as_bytes());
    let header = fixture::header(n);
    let resource = vec![0xc1; fixture::RESOURCE_BYTES];
    let version = 2u32.to_le_bytes();
    let decoded = repository.bounded_revision_envelope(revision)?;
    checked(
        decoded.project() == repository.project(),
        "payload oracle revision project",
    )?;
    let root = decoded.root().ok_or("payload oracle empty root")?;
    let overhead = limits
        .max_key_bytes
        .checked_add(10)
        .ok_or("payload oracle read cap")?;
    let caps = RecordReadLimits {
        max_records: limits
            .max_records
            .checked_add(1)
            .ok_or("payload oracle read count")?,
        max_value_bytes: limits
            .max_record_bytes
            .checked_add(overhead)
            .ok_or("payload oracle read size")?
            .max(manifest.len()),
        max_total_bytes: limits
            .max_records
            .checked_mul(10)
            .and_then(|v| v.checked_add(limits.max_total_bytes))
            .and_then(|v| v.checked_add(manifest.len()))
            .ok_or("payload oracle read bytes")?,
    };
    let mut manifest_count = 0;
    let mut records = 0u64;
    let mut raw_bytes = 0u64;
    let mut sum = [0u8; 32];
    let report = repository.visit_records(revision, caps, |identifier, bytes| {
        let fail = |text: &str| gitb_core::Error::Integrity(text.into());
        if identifier == manifest_id {
            if bytes != manifest || manifest_count != 0 {
                return Err(fail("payload oracle manifest"));
            }
            manifest_count += 1;
            return Ok(());
        }
        if bytes.len() < 10 || &bytes[..5] != b"gbbr\x01" {
            return Err(fail("payload oracle projection framing"));
        }
        let length = u32::from_be_bytes(bytes[5..9].try_into().expect("fixed length")) as usize;
        if length == 0 || length > limits.max_key_bytes.saturating_add(1) {
            return Err(fail("payload oracle projected key bound"));
        }
        let end = 9usize
            .checked_add(length)
            .ok_or_else(|| fail("payload oracle projection length"))?;
        let raw_key = bytes
            .get(9..end)
            .ok_or_else(|| fail("payload oracle projection key"))?;
        let raw = bytes
            .get(end..)
            .ok_or_else(|| fail("payload oracle projection raw"))?;
        let mut projected = Sha256::new();
        projected.update(b"gitb/bimopen-record-id/v1\0");
        projected.update(raw_key);
        if id(projected) != identifier {
            return Err(fail("payload oracle projected identity"));
        }
        let (tag, payload) = (raw_key[0], &raw_key[1..]);
        let expected: Cow<'_, [u8]> = match (tag, payload) {
            (0, b"format") => Cow::Borrowed(b"bimopen"),
            (0, b"header") => Cow::Borrowed(&header),
            (0, b"version") => Cow::Borrowed(&version),
            (4, value) if value == fixture::RESOURCE_KEY => Cow::Borrowed(&resource),
            (1..=3, value) if value.len() == 8 => {
                let native_id = u64::from_be_bytes(value.try_into().expect("fixed numeric key"));
                if !(1..=n).contains(&native_id) {
                    return Err(fail("payload oracle unexpected numeric key"));
                }
                let expected_tag = match fixture::node_key(native_id, state) {
                    Some(RecordKey::Element(_)) => 1,
                    Some(RecordKey::Type(_)) => 2,
                    Some(RecordKey::View(_)) => 3,
                    _ => return Err(fail("payload oracle deleted native key")),
                };
                if tag != expected_tag {
                    return Err(fail("payload oracle native placement"));
                }
                Cow::Owned(fixture::element(native_id, n, state))
            }
            _ => return Err(fail("payload oracle unexpected native key")),
        };
        if raw != expected.as_ref() {
            return Err(fail("payload oracle exact raw value"));
        }
        records += 1;
        raw_bytes = raw_bytes
            .checked_add(payload.len() as u64)
            .and_then(|v| v.checked_add(raw.len() as u64))
            .ok_or_else(|| fail("payload oracle raw bytes"))?;
        let mut hash = Sha256::new();
        hash.update(b"gitb/reference-index-scale/payload-row/v1\0");
        hash.update([tag]);
        framed(&mut hash, payload);
        framed(&mut hash, raw);
        add_digest(&mut sum, hash.finalize().into());
        Ok(())
    })?;
    checked(
        manifest_count == 1
            && records == fixture::rows(n, state)
            && report.records == records as usize + 1,
        "payload oracle complete row set",
    )?;
    Ok(
        json!({"state":state.label(),"project":repository.project(),"revision":revision,"root":root,"records":records,"saved_objects":fixture::saved(n,state),
        "raw_key_value_bytes":raw_bytes,"unordered_row_sha256_sum":ContentId::from_bytes(sum),"manifest_checked":true,"projected_ids_checked":true,
        "core_walk":report,"scope":"exact per-row bytes and finite-keyset/cardinality checks; modular hash sum is diagnostic evidence, not an authentication or membership proof"}),
    )
}
