// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic complete recognized-reference inspection; not geometry or full dependencies.
#![recursion_limit = "256"]
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    references::{
        self, ReferenceAudit, ReferenceEdge, ReferenceLimits, ReferenceNode, ReferenceSource,
    },
    repository::{self, ImportRequest, import_snapshot, load_snapshot},
};
use bimv_core::{ContentId, ProjectId, Repository, TransactionId};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    mem::{size_of, size_of_val},
    path::Path,
    time::Instant,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const RESOURCE_BYTES: usize = 1 << 20;
const QUERY_SAMPLES: usize = 101;
const REPORT_LIMIT: usize = 64;
const RESOURCE_KEY: &[u8] = &[255, 0, 128];
fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn phase(name: &str, count: u64) {
    eprintln!("{}", json!({"phase":name,"saved_objects":count}));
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
fn number_field(bytes: &mut Vec<u8>, name: &str, value: u64) {
    string(bytes, name);
    uint(bytes, value);
}
fn wall_count(count: u64) -> u64 {
    (count - 4) / 2
}
fn kind(id: u64, count: u64) -> &'static str {
    match id {
        1 | 2 => "Level",
        3 => "WallType",
        4 => "OpeningType",
        _ if id <= wall_count(count) + 4 => "Wall",
        _ => "Opening",
    }
}
fn node_key(id: u64) -> RecordKey {
    if id == 3 || id == 4 {
        RecordKey::Type(id)
    } else {
        RecordKey::Element(id)
    }
}
fn element(id: u64, count: u64) -> Vec<u8> {
    let kind = kind(id, count);
    let mut bytes = vec![
        1,
        match kind {
            "Wall" => 0x86,
            "Opening" => 0x85,
            _ => 0x83,
        },
    ];
    number_field(&mut bytes, "id", id);
    string(&mut bytes, "element");
    string(&mut bytes, kind);
    // Deliberately not an ElementId path. It must not create an inferred edge.
    number_field(&mut bytes, "ordinary_integer", id ^ 0xa5a5_5a5a);
    match kind {
        "Wall" => {
            number_field(&mut bytes, "wall_type", 3);
            number_field(&mut bytes, "base_level", 1);
            string(&mut bytes, "top");
            bytes.push(0x81);
            string(&mut bytes, "Level");
            bytes.push(0x82);
            number_field(&mut bytes, "level", 2);
            number_field(&mut bytes, "offset", 0);
        }
        "Opening" => {
            number_field(&mut bytes, "opening_type", 4);
            number_field(&mut bytes, "host", id - wall_count(count));
        }
        _ => {}
    }
    bytes
}
fn extras(count: u64) -> BTreeMap<RecordKey, Vec<u8>> {
    let mut header = vec![0x83];
    string(&mut header, "format");
    string(&mut header, "bimopen");
    number_field(&mut header, "version", 1);
    string(&mut header, "pinned");
    header.push(0x93);
    for id in [5, 5, count] {
        uint(&mut header, id);
    }
    [
        (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
        (
            RecordKey::Meta("version".into()),
            2u32.to_le_bytes().to_vec(),
        ),
        (RecordKey::Meta("header".into()), header),
        (
            RecordKey::Blob(RESOURCE_KEY.to_vec()),
            vec![0xc1; RESOURCE_BYTES],
        ),
    ]
    .into()
}
fn fixture(count: u64) -> NativeSnapshot {
    let mut records = extras(count);
    for id in 1..=count {
        records.insert(node_key(id), element(id, count));
    }
    NativeSnapshot { records }
}
fn hash_key(hash: &mut Sha256, key: &RecordKey) {
    let (tag, payload): (u8, Vec<u8>) = match key {
        RecordKey::Meta(s) => (0, s.as_bytes().to_vec()),
        RecordKey::Element(id) => (1, id.to_be_bytes().to_vec()),
        RecordKey::Type(id) => (2, id.to_be_bytes().to_vec()),
        RecordKey::View(id) => (3, id.to_be_bytes().to_vec()),
        RecordKey::Blob(s) => (4, s.clone()),
        RecordKey::Family(id) => (5, id.to_be_bytes().to_vec()),
        RecordKey::Journal(id) => (6, id.to_be_bytes().to_vec()),
    };
    hash.update([tag]);
    hash.update((payload.len() as u64).to_be_bytes());
    hash.update(payload);
}
fn hex(hash: Sha256) -> ContentId {
    ContentId::from_bytes(hash.finalize().into())
}
fn payload_oracle(snapshot: &NativeSnapshot, count: u64) -> Result<Value> {
    assert_eq!(snapshot.records.len(), usize::try_from(count)? + 4);
    let extra = extras(count);
    let mut native = Sha256::new();
    native.update(b"bimv/bimopen-merge-snapshot/v1\0");
    native.update((count + 4).to_be_bytes());
    let mut ordered = Sha256::new();
    ordered.update(b"bimv/reference-scale/raw/v1\0");
    ordered.update((count + 4).to_be_bytes());
    let mut raw_bytes = 0u64;
    for (key, value) in &snapshot.records {
        let expected = match key {
            RecordKey::Element(id) if (1..=count).contains(id) && *id != 3 && *id != 4 => {
                element(*id, count)
            }
            RecordKey::Type(id) if *id == 3 || *id == 4 => element(*id, count),
            _ => extra
                .get(key)
                .ok_or("unexpected full-payload oracle key")?
                .clone(),
        };
        assert_eq!(*value, expected, "native preservation oracle {key:?}");
        let key_len = match key {
            RecordKey::Meta(s) => s.len(),
            RecordKey::Blob(s) => s.len(),
            _ => 8,
        };
        raw_bytes = raw_bytes
            .checked_add(u64::try_from(key_len + value.len())?)
            .ok_or("raw-byte overflow")?;
        for hash in [&mut native, &mut ordered] {
            hash_key(hash, key);
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value);
        }
    }
    Ok(
        json!({"records":count+4,"saved_objects":count,"raw_key_value_bytes":raw_bytes,
        "native_snapshot_commitment":hex(native),"ordered_payload_sha256":hex(ordered)}),
    )
}
fn edges(count: u64) -> u64 {
    5 * wall_count(count) + 3
}
// The expected target/source stream is generated from cohort arithmetic, not
// from the production reference catalog, reported counters or a second graph.
fn expected_dependents(
    target: u64,
    count: u64,
    mut visit: impl FnMut(RecordKey, &'static str, &'static [&'static str]),
) {
    let walls = wall_count(count);
    match target {
        1..=3 => {
            let (path, expected): (&str, &[&str]) = match target {
                1 => ("base_level", &["Level"]),
                2 => ("top.Level.level", &["Level"]),
                _ => ("wall_type", &["WallType"]),
            };
            for id in 5..=walls + 4 {
                visit(RecordKey::Element(id), path, expected);
            }
        }
        4 => {
            for id in walls + 5..=count {
                visit(RecordKey::Element(id), "opening_type", &["OpeningType"]);
            }
        }
        5.. if target <= walls + 4 => {
            if target == 5 {
                for _ in 0..2 {
                    visit(RecordKey::Meta("header".into()), "pinned[]", &[]);
                }
            }
            visit(RecordKey::Element(target + walls), "host", &["Wall"]);
        }
        _ if target == count => visit(RecordKey::Meta("header".into()), "pinned[]", &[]),
        _ => {}
    }
}
fn dependent_count(target: u64, count: u64) -> usize {
    let walls = wall_count(count);
    match target {
        1..=4 => walls as usize,
        5 => 3,
        _ if (6..=walls + 4).contains(&target) => 1,
        _ if target == count => 1,
        _ => 0,
    }
}
fn graph_oracle(audit: &ReferenceAudit, count: u64) -> Result<Value> {
    let summary = audit.summary();
    assert_eq!(
        (summary.records, summary.elements, summary.edges),
        ((count + 4) as usize, count as usize, edges(count) as usize)
    );
    assert_eq!(
        (summary.missing_targets, summary.unexpected_target_kinds),
        (0, 0)
    );
    assert_eq!(
        (
            summary.unsupported_records,
            summary.unsupported_observations
        ),
        ((count + 2) as usize, (count + 3) as usize)
    );
    assert!(!summary.complete_reference_coverage && !summary.semantically_validated);
    assert!(audit.issues().is_empty());
    let sampled_diagnostics = audit
        .unsupported()
        .iter()
        .try_fold(0usize, |total, sample| {
            let copied_key = match &sample.source {
                RecordKey::Meta(name) => name.len(),
                RecordKey::Blob(key) => key.len(),
                _ => 0,
            };
            total.checked_add(size_of_val(sample) + copied_key)
        })
        .ok_or("diagnostic staging overflow")?;
    let expected_staging = (count as usize)
        .checked_mul(size_of::<(u64, ReferenceNode)>())
        .unwrap()
        + (29 + 11 * wall_count(count)) as usize
        + (edges(count) as usize) * size_of::<ReferenceEdge>()
        + 18
        + sampled_diagnostics;
    assert_eq!(summary.staging_bytes_charged, expected_staging);
    let mut node_hash = Sha256::new();
    node_hash.update(b"bimv/reference-scale/nodes/v1\0");
    let mut node_count = 0u64;
    for node in audit.nodes() {
        node_count += 1;
        assert_eq!(node.id, node_count);
        assert_eq!(node.key, node_key(node_count));
        let expected_kind = kind(node_count, count);
        assert_eq!(node.kind.as_deref(), Some(expected_kind));
        node_hash.update(node.id.to_be_bytes());
        hash_key(&mut node_hash, &node.key);
        node_hash.update((expected_kind.len() as u64).to_be_bytes());
        node_hash.update(expected_kind.as_bytes());
    }
    assert_eq!(node_count, count);
    let mut edge_hash = Sha256::new();
    edge_hash.update(b"bimv/reference-scale/edges/v1\0");
    let mut reverse_hash = Sha256::new();
    reverse_hash.update(b"bimv/reference-scale/reverse/v1\0");
    let mut position = 0usize;
    for target in 1..=count + 1 {
        let actual = audit.dependents(target);
        assert_eq!(actual.len(), dependent_count(target, count));
        reverse_hash.update(target.to_be_bytes());
        reverse_hash.update((actual.len() as u64).to_be_bytes());
        let mut local = 0usize;
        expected_dependents(target, count, |source, path, expected| {
            let edge = &actual[local];
            assert!(std::ptr::eq(edge, &audit.edges()[position]));
            assert_eq!(
                (&edge.source, edge.path, edge.target, edge.expected_kinds),
                (&source, path, target, expected)
            );
            hash_key(&mut edge_hash, &edge.source);
            edge_hash.update((path.len() as u64).to_be_bytes());
            edge_hash.update(path.as_bytes());
            edge_hash.update(target.to_be_bytes());
            edge_hash.update((expected.len() as u64).to_be_bytes());
            for kind in expected {
                edge_hash.update((kind.len() as u64).to_be_bytes());
                edge_hash.update(kind.as_bytes());
            }
            local += 1;
            position += 1;
        });
        assert_eq!(local, actual.len());
    }
    assert_eq!(position, audit.edges().len());
    Ok(
        json!({"nodes":node_count,"edges":position,"reverse_ids_checked":count+1,
        "ordered_node_sha256":hex(node_hash),"ordered_edge_sha256":hex(edge_hash),"all_reverse_counts_sha256":hex(reverse_hash)}),
    )
}
fn limits(count: u64) -> Result<ReferenceLimits> {
    let records = usize::try_from(count.checked_add(4).ok_or("record count overflow")?)?;
    Ok(ReferenceLimits {
        adapter: AdapterLimits {
            max_records: records,
            max_record_bytes: RESOURCE_BYTES,
            max_total_bytes: usize::try_from(
                count
                    .checked_mul(256)
                    .and_then(|n| n.checked_add((RESOURCE_BYTES + 4096) as u64))
                    .ok_or("raw limit overflow")?,
            )?,
            max_key_bytes: 4096,
            max_file_bytes: 8 << 30,
        },
        parser: references::ReferenceParseLimits {
            max_nodes: count.checked_mul(2048).ok_or("node limit overflow")?,
            max_bytes: count.checked_mul(16384).ok_or("byte limit overflow")?,
            max_depth: 64,
            max_work: count.checked_mul(16384).ok_or("work limit overflow")?,
        },
        max_elements: usize::try_from(count)?,
        max_edges: usize::try_from(edges(count))?,
        max_staged_bytes: usize::try_from(
            count
                .checked_mul(512)
                .and_then(|n| n.checked_add(64 << 20))
                .ok_or("stage limit overflow")?,
        )?,
        max_kind_bytes: 64,
        max_diagnostics: 0,
    })
}
fn configuration(limits: ReferenceLimits) -> Value {
    json!({"adapter":{"max_records":limits.adapter.max_records,"max_record_bytes":limits.adapter.max_record_bytes,
        "max_total_bytes":limits.adapter.max_total_bytes,"max_key_bytes":limits.adapter.max_key_bytes,"max_file_bytes":limits.adapter.max_file_bytes},
        "parser":{"max_nodes":limits.parser.max_nodes,"max_bytes":limits.parser.max_bytes,"max_depth":limits.parser.max_depth,"max_work":limits.parser.max_work},
        "max_elements":limits.max_elements,"max_edges":limits.max_edges,"max_staged_bytes":limits.max_staged_bytes,
        "max_kind_bytes":limits.max_kind_bytes,"max_diagnostics":limits.max_diagnostics})
}
fn unchanged(
    repository: &Repository,
    path: &Path,
    revision: ContentId,
    witness: ContentId,
) -> Result<()> {
    assert_eq!(repository.head("main")?, Some(revision));
    assert_eq!(
        ContentId::hash(&fs::read(path.join(".bimv-storage/witness.json"))?),
        witness
    );
    assert_eq!(
        repository.bounded_revision(revision)?.transaction,
        TransactionId::from_bytes([222; 16])
    );
    Ok(())
}
struct CountWriter {
    bytes: u64,
}
impl Write for CountWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes = self
            .bytes
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("report byte overflow"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn query_samples(audit: &ReferenceAudit, count: u64) -> Result<Value> {
    let mut samples = Vec::new();
    let targets = [1, 2, 3, 4, 5, count, count + 1];
    for index in 0..QUERY_SAMPLES {
        let target = targets[index % targets.len()];
        let start = Instant::now();
        let selected = audit.dependents(target);
        let sample: Vec<_> = selected.iter().take(REPORT_LIMIT).collect();
        let report = json!({"summary":audit.summary(),"target":target.to_string(),"dependent_count":selected.len(),
            "dependents":sample,"dependents_truncated":selected.len()>sample.len(),"complete_reference_coverage":false});
        let mut writer = CountWriter { bytes: 0 };
        serde_json::to_writer(&mut writer, &report)?;
        let elapsed = ms(start);
        assert_eq!(selected.len(), dependent_count(target, count));
        samples.push(json!({"target":target.to_string(),"dependent_count":selected.len(),"sample_count":sample.len(),"serialized_bytes":writer.bytes,"elapsed_ms":elapsed}));
    }
    let times: Vec<_> = samples
        .iter()
        .map(|v| v["elapsed_ms"].as_f64().unwrap())
        .collect();
    let mut sorted = times.clone();
    sorted.sort_by(f64::total_cmp);
    Ok(
        json!({"sample_limit":REPORT_LIMIT,"samples":samples,"timing":{"count":QUERY_SAMPLES,"first_ms":times[0],
        "minimum_ms":sorted[0],"p50_ms":sorted[QUERY_SAMPLES/2],"p95_ms":sorted[(QUERY_SAMPLES*95).div_ceil(100)-1],
        "p99_ms":sorted[(QUERY_SAMPLES*99).div_ceil(100)-1],"maximum_ms":sorted[QUERY_SAMPLES-1],"total_ms":times.iter().sum::<f64>()}}),
    )
}
fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let count: u64 = args
        .next()
        .ok_or("provide one even saved-object count >= 6")?
        .parse()?;
    if args.next().is_some() || !(6..=10_000_000).contains(&count) || !count.is_multiple_of(2) {
        return Err("provide exactly one even saved-object count in 6..=10000000".into());
    }
    let configured = limits(count)?;
    let mut stages = BTreeMap::new();
    let mut builder = tempfile::Builder::new();
    builder.prefix("native-reference-scale-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir()?;
    let path = directory.path().join("repository");
    phase("fixture", count);
    let start = Instant::now();
    let snapshot = fixture(count);
    stages.insert("fixture_ms", ms(start));
    phase("portable_audit", count);
    let start = Instant::now();
    let portable = references::audit_snapshot(&snapshot, configured)?;
    stages.insert("portable_audit_ms", ms(start));
    phase("portable_graph_oracle", count);
    let start = Instant::now();
    let portable_oracle = graph_oracle(&portable, count)?;
    stages.insert("portable_graph_oracle_ms", ms(start));
    let portable_summary = serde_json::to_value(portable.summary())?;
    let source_commitment = match portable.summary().source {
        ReferenceSource::Snapshot { commitment } => commitment,
        _ => return Err("unexpected portable source".into()),
    };
    drop(portable);
    phase("repository_create", count);
    let start = Instant::now();
    let mut repository = Repository::create(&path, ProjectId::from_bytes([221; 16]))?;
    stages.insert("repository_create_ms", ms(start));
    let request = ImportRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([222; 16]),
        expected_head: None,
        message: "Synthetic recognized-reference model".into(),
    };
    phase("native_import", count);
    let start = Instant::now();
    let imported = import_snapshot(&mut repository, &snapshot, &request, configured.adapter)?;
    stages.insert("native_import_ms", ms(start));
    let revision = imported.revision.ok_or("missing initial revision")?;
    let receipt = imported.receipt.as_ref().ok_or("missing initial receipt")?;
    assert!(!imported.unchanged && !receipt.replayed);
    assert_eq!(imported.changed_records, (count + 4) as usize);
    assert_eq!(receipt.stats.objects_inserted, 2 * count + 11);
    let initial_revision = repository.bounded_revision(revision)?;
    let root = initial_revision.root;
    let witness = ContentId::hash(&fs::read(path.join(".bimv-storage/witness.json"))?);
    phase("retained_import_retry", count);
    let start = Instant::now();
    let retry = import_snapshot(&mut repository, &snapshot, &request, configured.adapter)?;
    stages.insert("retained_import_retry_ms", ms(start));
    assert_eq!(retry.revision, Some(revision));
    let retry_receipt = retry.receipt.as_ref().ok_or("missing retry receipt")?;
    assert!(retry_receipt.replayed);
    assert_eq!(
        (
            retry_receipt.stats.objects_inserted,
            retry_receipt.stats.bytes_inserted
        ),
        (0, 0)
    );
    unchanged(&repository, &path, revision, witness)?;
    phase("initial_payload_oracle", count);
    let start = Instant::now();
    let initial_payload = payload_oracle(&snapshot, count)?;
    stages.insert("initial_payload_oracle_ms", ms(start));
    assert_eq!(
        initial_payload["native_snapshot_commitment"],
        json!(source_commitment)
    );
    drop(snapshot);
    drop(repository);
    phase("repository_reopen", count);
    let start = Instant::now();
    let repository = Repository::open(&path)?;
    stages.insert("repository_reopen_ms", ms(start));
    phase("native_cold_audit", count);
    let start = Instant::now();
    let cold = repository::audit_references(&repository, revision, configured)?;
    stages.insert("native_cold_audit_ms", ms(start));
    phase("cold_graph_oracle", count);
    let start = Instant::now();
    let cold_oracle = graph_oracle(&cold, count)?;
    stages.insert("cold_graph_oracle_ms", ms(start));
    assert_eq!(cold_oracle, portable_oracle);
    let cold_summary = serde_json::to_value(cold.summary())?;
    phase("reused_graph_reports", count);
    let start = Instant::now();
    let query_reports = query_samples(&cold, count)?;
    stages.insert("reused_graph_reports_ms", ms(start));
    drop(cold);
    unchanged(&repository, &path, revision, witness)?;
    phase("native_warm_audit", count);
    let start = Instant::now();
    let warm = repository::audit_references(&repository, revision, configured)?;
    stages.insert("native_warm_audit_ms", ms(start));
    phase("warm_graph_oracle", count);
    let start = Instant::now();
    let warm_oracle = graph_oracle(&warm, count)?;
    stages.insert("warm_graph_oracle_ms", ms(start));
    assert_eq!(warm_oracle, portable_oracle);
    let warm_summary = serde_json::to_value(warm.summary())?;
    assert_eq!(warm_summary, cold_summary);
    drop(warm);
    phase("native_payload_oracle", count);
    let start = Instant::now();
    let loaded = load_snapshot(&repository, revision, configured.adapter)?;
    let native_payload = payload_oracle(&loaded, count)?;
    stages.insert("native_payload_oracle_ms", ms(start));
    drop(loaded);
    assert_eq!(native_payload, initial_payload);
    unchanged(&repository, &path, revision, witness)?;
    phase("default_quota_probe", count);
    let start = Instant::now();
    let default_probe = match repository::audit_references(
        &repository,
        revision,
        ReferenceLimits::default(),
    ) {
        Ok(audit) => {
            graph_oracle(&audit, count)?;
            json!({"completed":true,"configuration":configuration(ReferenceLimits::default()),"summary":audit.summary()})
        }
        Err(bimv_bimopen::Error::Limit(label)) => {
            json!({"completed":false,"configuration":configuration(ReferenceLimits::default()),"limit":label,"partial_success":false})
        }
        Err(error) => return Err(error.into()),
    };
    stages.insert("default_quota_probe_ms", ms(start));
    unchanged(&repository, &path, revision, witness)?;
    phase("zero_edge_quota_probe", count);
    let start = Instant::now();
    assert!(matches!(
        repository::audit_references(
            &repository,
            revision,
            ReferenceLimits {
                max_edges: 0,
                ..configured
            }
        ),
        Err(bimv_bimopen::Error::Limit("reference edge count"))
    ));
    stages.insert("zero_edge_quota_probe_ms", ms(start));
    unchanged(&repository, &path, revision, witness)?;
    assert_eq!(repository.bounded_revision(revision)?.root, root);
    println!(
        "{}",
        serde_json::to_string(&json!({
            "workload":"recognized-native-reference-scale-v1","saved_objects":count,"raw_records":count+4,"recognized_edges":edges(count),
            "walls":wall_count(count),"openings":wall_count(count),"resource_bytes":RESOURCE_BYTES,"revision":revision,"initial_revision":initial_revision,"root":root,
            "configuration":configuration(configured),"abi_sizes":{"node_entry":size_of::<(u64,ReferenceNode)>(),"edge_entry":size_of::<ReferenceEdge>()},"stages":stages,"portable_summary":portable_summary,"native_cold_summary":cold_summary,
            "native_warm_summary":warm_summary,"graph_oracle":portable_oracle,"initial_payload_oracle":initial_payload,
            "native_payload_oracle":native_payload,"query_reports":query_reports,"default_quota_probe":default_probe,
            "initial_receipt":receipt,"retained_import_receipt":retry_receipt,
            "checks":{"all_nodes_edges_reverse_ids":true,"complete_payload_preserved":true,"same_snapshot_revision_graph":true,
                "retained_import_retry":true,"head_root_witness_unchanged":true,"zero_edge_refusal_no_partial_success":true,
                "partial_dependency_coverage_explicit":true},
            "scope":{"cold":"new native handle and new graph, not cold OS/storage caches",
                "audits":"whole snapshot commitment/validation/graph versus whole pinned revision validation/graph; no edited model or semantic certificate",
                "queries":"101 lookups plus bounded JSON report serialization over a reused graph, after the full graph oracle; no native reads",
                "rss":"whole process includes fixture/import/request/native caches, one graph at a time, full payload loads and independent oracles; not isolated graph or steady-state memory",
                "default_probe":"complete default-limits native audit plus full graph oracle if it succeeds; limit refusal returns no graph",
            "history":"one initial model revision and exact retry, not long-history/full backup/recovery qualification"}
        }))?
    );
    Ok(())
}
