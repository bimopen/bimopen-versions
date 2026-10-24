// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Real reference-inspection subprocesses with independently framed native data.
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    repository::{ImportRequest, import_snapshot},
};
use gitb_core::{ContentId, MaintenanceLimits, ProjectId, Repository, TransactionId};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const HIGH: u64 = u64::MAX - 3;

// Encode the fixture independently of the production MessagePack navigator.
fn pack_into(bytes: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => bytes.push(0xc0),
        Value::Bool(value) => bytes.push(if *value { 0xc3 } else { 0xc2 }),
        Value::Number(value) => {
            bytes.push(0xcf);
            bytes.extend(value.as_u64().unwrap().to_be_bytes());
        }
        Value::String(value) => {
            bytes.push(0xdb);
            bytes.extend(u32::try_from(value.len()).unwrap().to_be_bytes());
            bytes.extend(value.as_bytes());
        }
        Value::Array(values) => {
            bytes.push(0xdd);
            bytes.extend(u32::try_from(values.len()).unwrap().to_be_bytes());
            for value in values {
                pack_into(bytes, value);
            }
        }
        Value::Object(values) => {
            bytes.push(0xdf);
            bytes.extend(u32::try_from(values.len()).unwrap().to_be_bytes());
            for (key, value) in values {
                pack_into(bytes, &Value::String(key.clone()));
                pack_into(bytes, value);
            }
        }
    }
}
fn pack(value: Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    pack_into(&mut bytes, &value);
    bytes
}
fn element(id: u64, kind: &str, fields: Value) -> Vec<u8> {
    let mut fields = fields.as_object().unwrap().clone();
    fields.insert("id".into(), json!(id));
    fields.insert("element".into(), json!(kind));
    let mut bytes = vec![1];
    pack_into(&mut bytes, &Value::Object(fields));
    bytes
}
fn snapshot() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (
                RecordKey::Meta("header".into()),
                pack(json!({
                    "format":"bimopen", "version":1, "pinned":[HIGH], "hidden":[[null,HIGH]],
                })),
            ),
            (RecordKey::Element(1), element(1, "Level", json!({}))),
            (RecordKey::Type(2), element(2, "WallType", json!({}))),
            (RecordKey::Type(3), element(3, "OpeningType", json!({}))),
            (
                RecordKey::Element(HIGH),
                element(
                    HIGH,
                    "Wall",
                    json!({
                        "wall_type":2,"base_level":1,"top":{"Height":3},"ordinary_integer":999,
                    }),
                ),
            ),
            (
                RecordKey::Element(6),
                element(6, "Opening", json!({"opening_type":3,"host":HIGH})),
            ),
            (
                RecordKey::Element(7),
                element(7, "Opening", json!({"opening_type":1,"host":999})),
            ),
            (
                RecordKey::Element(8),
                element(8, "FutureElement", json!({"host":HIGH,"target":777})),
            ),
            (RecordKey::Blob(vec![255, 0, 128]), vec![0xc1, 255, 0]),
        ]
        .into(),
    }
}
fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(args)
        .output()
        .unwrap()
}
fn succeeded(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}
fn failed(output: Output, expected: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(expected), "{error}");
}
struct Fixture {
    repository: PathBuf,
    revision: ContentId,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp");
        fs::create_dir_all(&parent).unwrap();
        let mut builder = tempfile::Builder::new();
        builder.prefix("references-cli-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(parent).unwrap();
        let repository = directory.path().join("repository");
        let mut repo = Repository::create(&repository, ProjectId::from_bytes([208; 16])).unwrap();
        let revision = import_snapshot(
            &mut repo,
            &snapshot(),
            &ImportRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([209; 16]),
                expected_head: None,
                message: "Recognized-reference subprocess fixture".into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        drop(repo);
        Self {
            repository,
            revision,
            _directory: directory,
        }
    }
    fn invoke(&self, extras: &[&str]) -> Output {
        let revision = self.revision.to_string();
        let mut args = vec!["bimopen", "references", path(&self.repository), &revision];
        args.extend(extras);
        call(&args)
    }
    fn unchanged(&self) -> (Vec<u8>, Vec<u8>) {
        let repository = Repository::open(&self.repository).unwrap();
        let mut backup = Vec::new();
        repository
            .write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        (
            backup,
            fs::read(self.repository.join(".gitb-storage/witness.json")).unwrap(),
        )
    }
}

#[test]
fn recognized_host_dependents_keep_high_ids_exact_and_do_not_publish() {
    let fixture = Fixture::new();
    let before = fixture.unchanged();
    let high = HIGH.to_string();
    let result = succeeded(fixture.invoke(&["--dependents-of", &high]));
    assert_eq!(result["read_only"], true);
    assert_eq!(result["complete_reference_coverage"], false);
    assert_eq!(result["semantically_validated"], false);
    assert_eq!(
        result["summary"]["source"]["revision"],
        json!(fixture.revision)
    );
    assert_eq!(result["summary"]["records"], 11);
    assert_eq!(result["summary"]["elements"], 7);
    // Two header paths, two Wall paths, and two paths for each Opening.
    assert_eq!(result["summary"]["edges"], 8);
    assert_eq!(result["summary"]["missing_targets"], 1);
    assert_eq!(result["summary"]["unexpected_target_kinds"], 1);
    assert!(
        result["summary"]["unsupported_observations"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(result["dependent_count"], 3);
    assert_eq!(result["dependents_of"], high);
    let samples = result["dependents"].as_array().unwrap();
    assert_eq!(samples.len(), 3);
    let routes: BTreeSet<_> = samples
        .iter()
        .map(|edge| {
            assert_eq!(edge["target"], HIGH.to_string());
            edge["path"].as_str().unwrap()
        })
        .collect();
    assert_eq!(routes, BTreeSet::from(["hidden[][1]", "pinned[]", "host"]));
    assert!(
        samples
            .iter()
            .any(|edge| edge["source"] == json!({"element":"6"}) && edge["path"] == "host")
    );
    assert_eq!(result["issues"].as_array().unwrap().len(), 2);
    assert_eq!(fixture.unchanged(), before);
}

#[test]
fn display_and_diagnostic_zero_caps_preserve_exact_counts_without_payload_samples() {
    let fixture = Fixture::new();
    let before = fixture.unchanged();
    let high = HIGH.to_string();
    let full = succeeded(fixture.invoke(&["--dependents-of", &high]));
    let zero = succeeded(fixture.invoke(&[
        "--dependents-of",
        &high,
        "--limit",
        "0",
        "--max-reference-diagnostics",
        "0",
    ]));
    for field in [
        "records",
        "elements",
        "edges",
        "missing_targets",
        "unexpected_target_kinds",
        "unsupported_records",
        "unsupported_observations",
    ] {
        assert_eq!(zero["summary"][field], full["summary"][field]);
    }
    assert_eq!(zero["dependent_count"], 3);
    for field in ["issues", "unsupported", "dependents"] {
        assert_eq!(zero[field], json!([]));
    }
    for field in [
        "issues_truncated",
        "unsupported_truncated",
        "dependents_truncated",
    ] {
        assert_eq!(zero[field], true);
    }
    assert_eq!(zero["summary"]["issue_samples_truncated"], true);
    assert_eq!(zero["summary"]["unsupported_samples_truncated"], true);
    assert_eq!(fixture.unchanged(), before);
}

#[test]
fn parser_and_owned_graph_quotas_refuse_without_changing_archive_or_witness() {
    let fixture = Fixture::new();
    let before = fixture.unchanged();
    for (flag, error) in [
        ("--max-reference-nodes", "MessagePack navigation nodes"),
        ("--max-reference-bytes", "MessagePack navigation bytes"),
        ("--max-reference-work", "MessagePack navigation work"),
        ("--max-reference-depth", "MessagePack navigation depth"),
        ("--max-reference-elements", "reference element count"),
        ("--max-reference-edges", "reference edge count"),
        ("--max-reference-staged-bytes", "reference graph staging"),
        ("--max-reference-kind-bytes", "reference kind bytes"),
    ] {
        failed(fixture.invoke(&[flag, "0"]), error);
        assert_eq!(fixture.unchanged(), before, "quota {flag}");
    }
    let after = succeeded(fixture.invoke(&[]));
    assert_eq!(after["summary"]["edges"], 8);
    assert_eq!(fixture.unchanged(), before);
}

#[test]
fn invalid_display_cap_is_rejected_before_missing_repository_access() {
    let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp");
    fs::create_dir_all(&parent).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("reference-limit-cli-")
        .tempdir_in(parent)
        .unwrap();
    let missing = directory.path().join("missing-repository");
    failed(
        call(&[
            "bimopen",
            "references",
            path(&missing),
            &ContentId::from_bytes([210; 32]).to_string(),
            "--limit",
            "1001",
        ]),
        "reference sample limit exceeds 1000",
    );
    assert!(!missing.exists());
}
