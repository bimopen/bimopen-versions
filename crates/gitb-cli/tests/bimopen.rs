// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use gitb_bimopen::{AdapterLimits, NativeSnapshot, RecordKey, native};
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Output},
};
const PROJECT: &str = "11111111111111111111111111111111";
const HIGH: u64 = 9_007_199_254_740_999;
const HIGH_TEXT: &str = "9007199254740999";
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(args)
        .output()
        .unwrap()
}
fn ok(args: &[&str]) -> Value {
    let output = call(args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
}
fn fail(args: &[&str], expected: &str) {
    let output = call(args);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let value: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert!(
        value["error"].as_str().unwrap().contains(expected),
        "{value}"
    );
}
fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}
fn element(id: u64, value: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x83, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        0xcc, value,
    ]);
    bytes
}
fn snapshot() -> NativeSnapshot {
    let mut s = NativeSnapshot::default();
    for (key, bytes) in [
        (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
        (
            RecordKey::Meta("version".into()),
            2_u32.to_le_bytes().to_vec(),
        ),
        (RecordKey::Meta("header".into()), vec![0x80]),
        (RecordKey::Meta("journal_header".into()), vec![0x80]),
        (RecordKey::Meta("future_metadata".into()), vec![255, 0, 128]),
        (RecordKey::Element(HIGH), element(HIGH, 1)),
        (RecordKey::Type(2), element(2, 1)),
        (RecordKey::View(3), element(3, 1)),
        (RecordKey::Blob(vec![0, 255]), vec![0, 255, 128]),
        (RecordKey::Family(4), vec![0, 255, 128]),
        (RecordKey::Journal(HIGH), element(HIGH, 1)),
    ] {
        s.records.insert(key, bytes);
    }
    s
}
fn write(s: &NativeSnapshot, p: &Path) {
    native::write_new(s, p, AdapterLimits::default()).unwrap();
}
fn import(repo: &Path, source: &Path) -> Value {
    ok(&["bimopen", "import", path(repo), path(source)])
}
#[test]
fn local_native_flow_preserves_source_and_all_archived_rows() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let source = temp.path().join("source.bimopen");
    let original = snapshot();
    write(&original, &source);
    let source_bytes = std::fs::read(&source).unwrap();
    ok(&["init", path(&repo), "--project", PROJECT]);
    let first = import(&repo, &source);
    let a = first["import"]["revision"].as_str().unwrap();
    assert_eq!(first["attribution"], "unattributed-draft");
    assert_eq!(std::fs::read(&source).unwrap(), source_bytes);
    let transaction = first["transaction"].as_str().unwrap();
    let retry = ok(&[
        "bimopen",
        "import",
        path(&repo),
        path(&source),
        "--transaction",
        transaction,
        "--expected-empty",
    ]);
    assert_eq!(retry["import"]["receipt"]["replayed"], true);
    let unchanged = import(&repo, &source);
    assert_eq!(unchanged["import"]["unchanged"], true);
    assert!(unchanged["import"]["receipt"].is_null());
    assert_eq!(unchanged["import"]["revision"], a);
    let mut modified = original.clone();
    modified
        .records
        .insert(RecordKey::Element(HIGH), element(HIGH, 2));
    modified.records.remove(&RecordKey::Type(2));
    modified
        .records
        .insert(RecordKey::Element(5), element(5, 1));
    modified.records.insert(
        RecordKey::Meta("header".into()),
        vec![0x81, 0xa1, b'x', 0xcc, 5],
    );
    modified
        .records
        .insert(RecordKey::Blob(vec![0, 255]), vec![4, 5]);
    modified.records.insert(RecordKey::Family(4), vec![6, 7]);
    let source2 = temp.path().join("updated.bimopen");
    write(&modified, &source2);
    let second = import(&repo, &source2);
    let b = second["import"]["revision"].as_str().unwrap();
    let diff = ok(&["bimopen", "diff", path(&repo), a, b]);
    assert_eq!(diff["changed_records"], 6);
    assert_eq!(diff["changed_elements"], 3);
    assert!(
        diff["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == HIGH_TEXT)
    );
    assert!(
        diff["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["key"]["element"] == HIGH_TEXT)
    );
    let recovered = ok(&["bimopen", "diff", path(&repo), a, b, "--state", "recovered"]);
    assert_eq!(recovered["changed_elements"], 2); // Unchanged journal overlays the saved edit.
    assert_eq!(recovered["changed_records"], 6);
    let limited = ok(&["bimopen", "diff", path(&repo), a, b, "--limit", "0"]);
    assert_eq!(limited["elements"], serde_json::json!([]));
    assert_eq!(limited["records_truncated"], true);
    let history = ok(&["bimopen", "history", path(&repo), "--limit", "1"]);
    assert_eq!(history["versions"][0]["revision"], b);
    assert_eq!(history["truncated"], true);
    let next = history["next_revision"].as_str().unwrap();
    let older = ok(&["bimopen", "history", path(&repo), "--start", next]);
    assert_eq!(older["versions"][0]["revision"], a);
    assert_eq!(older["truncated"], false);
    ok(&["branch", path(&repo), "alternative", "--from", a]);
    assert_eq!(
        ok(&["bimopen", "history", path(&repo), "--branch", "alternative"])["versions"][0]["revision"],
        a
    );
    for (revision, expected, name) in [(a, &original, "old"), (b, &modified, "new")] {
        let output = temp.path().join(name);
        let report = ok(&["bimopen", "export", path(&repo), revision, path(&output)]);
        assert_eq!(report["materialized_recovered_state"], false);
        assert_eq!(
            native::read_exported_copy(&output, AdapterLimits::default()).unwrap(),
            *expected
        );
        let bytes = std::fs::read(&output).unwrap();
        fail(
            &["bimopen", "export", path(&repo), revision, path(&output)],
            "exist",
        );
        assert_eq!(std::fs::read(output).unwrap(), bytes);
    }
    fail(
        &["bimopen", "export", path(&repo), a, path(&source)],
        "exist",
    );
    assert_eq!(std::fs::read(source).unwrap(), source_bytes);
}
#[test]
fn native_input_and_output_limits_do_not_change_history() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let source = temp.path().join("input");
    write(&snapshot(), &source);
    ok(&["init", path(&repo), "--project", PROJECT]);
    for (flag, value) in [
        ("--max-records", "1"),
        ("--max-file-bytes", "1"),
        ("--max-total-bytes", "10"),
        ("--max-record-bytes", "1"),
    ] {
        fail(
            &["bimopen", "import", path(&repo), path(&source), flag, value],
            "limit",
        );
        assert!(ok(&["head", path(&repo)])["head"].is_null());
    }
    let imported = import(&repo, &source);
    let revision = imported["import"]["revision"].as_str().unwrap();
    let output = temp.path().join("output");
    fail(
        &[
            "bimopen",
            "export",
            path(&repo),
            revision,
            path(&output),
            "--max-records",
            "1",
        ],
        "limit",
    );
    assert!(!output.exists());
    fail(
        &["bimopen", "history", path(&repo), "--limit", "0"],
        "between",
    );
    fail(
        &[
            "bimopen",
            "diff",
            path(&repo),
            revision,
            revision,
            "--limit",
            "1001",
        ],
        "must not exceed",
    );
    assert_eq!(ok(&["head", path(&repo)])["head"], revision);
}
#[test]
fn bad_native_database_and_conflicting_original_head_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let source = temp.path().join("input");
    write(&snapshot(), &source);
    ok(&["init", path(&repo), "--project", PROJECT]);
    let imported = import(&repo, &source);
    let revision = imported["import"]["revision"].as_str().unwrap();
    fail(
        &[
            "bimopen",
            "import",
            path(&repo),
            path(&source),
            "--expected-empty",
        ],
        "branch",
    );
    let bad = temp.path().join("malformed");
    std::fs::write(&bad, b"not a native database").unwrap();
    fail(
        &["bimopen", "import", path(&repo), path(&bad)],
        "native storage",
    );
    assert_eq!(ok(&["head", path(&repo)])["head"], revision);
}
#[test]
fn unsupported_native_versions_and_invalid_envelopes_are_not_imported() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    ok(&["init", path(&repo), "--project", PROJECT]);
    for (name, version, malformed, error) in [
        ("future", 3_u32, false, "unsupported native format"),
        ("invalid", 2, true, "element id"),
    ] {
        let source = temp.path().join(name);
        write(&snapshot(), &source);
        {
            let db = redb::Database::create(&source).unwrap();
            let tx = db.begin_write().unwrap();
            {
                let mut table = tx
                    .open_table(redb::TableDefinition::<&str, &[u8]>::new("meta"))
                    .unwrap();
                table
                    .insert("version", version.to_le_bytes().as_slice())
                    .unwrap();
            }
            if malformed {
                let mut table = tx
                    .open_table(redb::TableDefinition::<u64, &[u8]>::new("elements"))
                    .unwrap();
                table.insert(HIGH, element(42, 1).as_slice()).unwrap();
            }
            tx.commit().unwrap();
        }
        let before = std::fs::read(&source).unwrap();
        fail(&["bimopen", "import", path(&repo), path(&source)], error);
        assert_eq!(std::fs::read(&source).unwrap(), before);
        assert!(ok(&["head", path(&repo)])["head"].is_null());
    }
}
#[test]
fn native_diff_bounds_unicode_kind_previews_without_changing_archived_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let source = temp.path().join("original");
    write(&snapshot(), &source);
    ok(&["init", path(&repo), "--project", PROJECT]);
    let first = import(&repo, &source);
    let before = first["import"]["revision"].as_str().unwrap();
    let kind = "界".repeat(200);
    let mut bytes = vec![1, 0x82, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(HIGH.to_be_bytes());
    bytes.extend([0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xda]);
    bytes.extend((kind.len() as u16).to_be_bytes());
    bytes.extend(kind.as_bytes());
    let mut updated = snapshot();
    updated.records.insert(RecordKey::Element(HIGH), bytes);
    let later = temp.path().join("later");
    write(&updated, &later);
    let second = import(&repo, &later);
    let after = second["import"]["revision"].as_str().unwrap();
    let diff = ok(&["bimopen", "diff", path(&repo), before, after]);
    let sample = &diff["elements"][0];
    assert!(sample["after_kind"].as_str().unwrap().len() <= 256);
    assert_eq!(sample["after_kind_truncated"], true);
    assert_eq!(sample["before_kind_truncated"], false);
    let output = temp.path().join("exported");
    ok(&["bimopen", "export", path(&repo), after, path(&output)]);
    assert_eq!(
        native::read_exported_copy(output, AdapterLimits::default()).unwrap(),
        updated
    );
}

#[test]
fn export_saved_and_recovered_materialize_exact_selected_rows() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let source = temp.path().join("source.bimopen");
    let mut original = snapshot();
    let recovered_header = vec![0x81, 0xa1, b'x', 0xcc, 5];
    original.records.insert(
        RecordKey::Meta("journal_header".into()),
        recovered_header.clone(),
    );
    original
        .records
        .insert(RecordKey::Journal(HIGH), element(HIGH, 9));
    original.records.insert(RecordKey::Journal(2), Vec::new());
    original
        .records
        .insert(RecordKey::Journal(5), element(5, 3));
    original.records.insert(RecordKey::Journal(9), Vec::new());
    write(&original, &source);
    let source_bytes = std::fs::read(&source).unwrap();
    ok(&["init", path(&repo), "--project", PROJECT]);
    let imported = import(&repo, &source);
    let revision = imported["import"]["revision"].as_str().unwrap();
    let witness = repo.join(".gitb-storage/witness.json");
    let before = std::fs::read(&witness).unwrap();

    let saved_file = temp.path().join("saved.bimopen");
    let saved = ok(&[
        "bimopen",
        "export",
        path(&repo),
        revision,
        path(&saved_file),
        "--state",
        "saved",
    ]);
    let mut expected = original.clone();
    expected.records.retain(|key, _| {
        !matches!(key, RecordKey::Journal(_))
            && !matches!(key, RecordKey::Meta(key) if key == "journal_header")
    });
    assert_eq!(saved["export_mode"], "saved");
    assert_eq!(saved["records"]["journal"], 0);
    assert_eq!(saved["source_journal_rows"], 4);
    assert_eq!(saved["source_journal_header"], true);
    assert_eq!(
        native::read_exported_copy(&saved_file, AdapterLimits::default()).unwrap(),
        expected
    );

    let recovered_file = temp.path().join("recovered.bimopen");
    let recovered_args = [
        "bimopen",
        "export",
        path(&repo),
        revision,
        path(&recovered_file),
        "--state",
        "recovered",
    ];
    fail(&recovered_args, "missing placement for journal upsert");
    assert!(!recovered_file.exists());
    let placements = temp.path().join("placements.json");
    let with_plan = [
        recovered_args.as_slice(),
        &["--placements", path(&placements)],
    ]
    .concat();
    let plan = |revision: &str, entries: Value| {
        std::fs::write(
            &placements,
            serde_json::to_vec(
                &serde_json::json!({"version": 1, "revision": revision, "placements": entries}),
            )
            .unwrap(),
        )
        .unwrap();
    };
    let entries = serde_json::json!([
        {"id": HIGH_TEXT, "table": "type"},
        {"id": "5", "table": "view"}
    ]);
    plan(&"00".repeat(32), entries.clone());
    fail(&with_plan, "source revision mismatch");
    let mut duplicate = entries.clone();
    duplicate.as_array_mut().unwrap().push(entries[0].clone());
    plan(revision, duplicate);
    fail(&with_plan, "duplicate journal placement");
    let mut unused = entries.clone();
    unused
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"id": "2", "table": "element"}));
    plan(revision, unused);
    fail(&with_plan, "does not name a journal upsert");
    assert!(!recovered_file.exists());
    plan(revision, entries);
    let recovered = ok(&with_plan);
    assert_eq!(recovered["materialized_recovered_state"], true);
    assert_eq!(recovered["records"]["journal"], 0);
    expected.records.remove(&RecordKey::Element(HIGH));
    expected.records.remove(&RecordKey::Type(2));
    expected
        .records
        .insert(RecordKey::Type(HIGH), element(HIGH, 9));
    expected.records.insert(RecordKey::View(5), element(5, 3));
    expected
        .records
        .insert(RecordKey::Meta("header".into()), recovered_header);
    assert_eq!(
        native::read_exported_copy(&recovered_file, AdapterLimits::default()).unwrap(),
        expected
    );
    assert_eq!(recovered["records"]["total"], expected.records.len());
    assert_eq!(std::fs::read(source).unwrap(), source_bytes);
    assert_eq!(std::fs::read(witness).unwrap(), before);
}
