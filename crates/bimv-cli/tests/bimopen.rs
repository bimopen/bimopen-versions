// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use bimv_bimopen::{AdapterLimits, NativeSnapshot, RecordKey, native};
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Output},
};
const PROJECT: &str = "11111111111111111111111111111111";
const HIGH: u64 = 9_007_199_254_740_999;
const HIGH_TEXT: &str = "9007199254740999";
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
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
    let delivery_path = temp.path().join("delivery.bimopen");
    let delivery = ok(&["bimopen", "deliver", path(&repo), a, path(&delivery_path)]);
    let receipt = &delivery["delivery_receipt"];
    assert_eq!(receipt["status"], "local_export_only");
    assert_eq!(receipt["project"], PROJECT);
    assert_eq!(receipt["revision"], a);
    assert_eq!(receipt["export_mode"], "raw-rows-with-journal");
    assert_eq!(receipt["native_codec"], "bimopen-native-v2/adapter-v1");
    assert_eq!(receipt["records"]["total"], original.records.len());
    assert_eq!(receipt["semantically_validated"], false);
    assert!(receipt.get("author").is_none());
    assert!(receipt.get("base").is_none());
    assert!(receipt.get("dependencies_complete").is_none());
    assert_eq!(
        native::read_exported_copy(&delivery_path, AdapterLimits::default()).unwrap(),
        original
    );
    let delivery_bytes = std::fs::read(&delivery_path).unwrap();
    fail(
        &["bimopen", "deliver", path(&repo), a, path(&delivery_path)],
        "exist",
    );
    assert_eq!(std::fs::read(&delivery_path).unwrap(), delivery_bytes);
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
    let witness = repo.join(".bimv-storage/witness.json");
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

#[test]
fn archives_native_2027_row_bytes_and_optional_tables_across_revisions() {
    use redb::{Database, ReadOnlyDatabase, ReadableDatabase, TableDefinition, TableHandle};
    const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
    const ELEMENTS: TableDefinition<u64, &[u8]> = TableDefinition::new("elements");
    const TYPES: TableDefinition<u64, &[u8]> = TableDefinition::new("types");
    const VIEWS: TableDefinition<u64, &[u8]> = TableDefinition::new("views");
    const CACHE: TableDefinition<u64, &[u8]> = TableDefinition::new("geometry_cache");
    const BLOBS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("blobs");
    const REFERENCES: TableDefinition<&str, &[u8]> = TableDefinition::new("references");
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let old_file = temp.path().join("old.bpr");
    let new_file = temp.path().join("new.bpr");
    for (source, payload, cache) in [
        (&old_file, b"first".as_slice(), true),
        (&new_file, b"second".as_slice(), false),
    ] {
        let db = Database::create(source).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut meta = tx.open_table(META).unwrap();
            meta.insert("format", b"bimopen".as_slice()).unwrap();
            meta.insert("format_version", 2027_u32.to_le_bytes().as_slice())
                .unwrap();
            meta.insert("header", b"opaque-header".as_slice()).unwrap();
            meta.insert("unknown_metadata", b"opaque-extra".as_slice())
                .unwrap();
            tx.open_table(ELEMENTS)
                .unwrap()
                .insert(HIGH, payload)
                .unwrap();
            tx.open_table(TYPES).unwrap();
            tx.open_table(VIEWS).unwrap();
            tx.open_table(BLOBS)
                .unwrap()
                .insert(b"binary\0key".as_slice(), b"blob\0bytes".as_slice())
                .unwrap();
            tx.open_table(REFERENCES)
                .unwrap()
                .insert("assets/missing.link", b"retained link".as_slice())
                .unwrap();
            if cache {
                tx.open_table(CACHE).unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let original = std::fs::read(&old_file).unwrap();
    ok(&["init", path(&repo), "--project", PROJECT]);
    fail(
        &[
            "bimopen",
            "import",
            path(&repo),
            path(&old_file),
            "--expected-empty",
        ],
        "Use `bimv bimopen archive import` for native 2027 files.",
    );
    assert!(ok(&["head", path(&repo)])["head"].is_null());
    assert_eq!(std::fs::read(&old_file).unwrap(), original);
    let first_request = [
        "bimopen",
        "archive",
        "import",
        path(&repo),
        path(&old_file),
        "--transaction",
        "11111111111111111111111111111111",
    ];
    let first = ok(&first_request);
    let first_id = first["revision"].as_str().unwrap();
    let update = [
        "bimopen",
        "archive",
        "import",
        path(&repo),
        path(&new_file),
        "--transaction",
        "22222222222222222222222222222222",
        "--expected-head",
        first_id,
        "--max-spool-bytes",
        "160",
    ];
    let directory_entries = || {
        let mut entries: Vec<_> = std::fs::read_dir(&repo)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort();
        entries
    };
    let files_before = directory_entries();
    let witness = repo.join(".bimv-storage/witness.json");
    let floor_before = std::fs::read(&witness).unwrap();
    fail(
        &[update.as_slice(), &["--max-staging-bytes", "1"]].concat(),
        "staging",
    );
    assert_eq!(directory_entries(), files_before);
    assert_eq!(std::fs::read(&witness).unwrap(), floor_before);
    let next = ok(&update);
    let next_id = next["revision"].as_str().unwrap();
    assert_ne!(next_id, first_id);
    assert_eq!(ok(&update)["receipt"]["replayed"], true);
    let first_retry = ok(&first_request);
    assert_eq!(first_retry["revision"], first_id);
    assert_eq!(first_retry["receipt"]["replayed"], true);
    let unchanged = ok(&[
        "bimopen",
        "archive",
        "import",
        path(&repo),
        path(&new_file),
        "--transaction",
        "33333333333333333333333333333333",
        "--expected-head",
        next_id,
        "--max-spool-bytes",
        "0",
    ]);
    assert_eq!(unchanged["unchanged"], true);
    fail(
        &[
            "bimopen",
            "archive",
            "import",
            path(&repo),
            path(&old_file),
            "--transaction",
            "33333333333333333333333333333333",
            "--expected-head",
            first_id,
        ],
        "head changed",
    );

    {
        use bimv_bimopen::native::archive2027::{ArchiveDiffOptions, diff};
        use bimv_core::{
            Repository,
            adapter::{Clock, NeverCancelled, OperationContext, OperationLimits},
        };

        struct ZeroClock;
        impl Clock for ZeroClock {
            fn now(&self) -> std::time::Duration {
                std::time::Duration::ZERO
            }
        }

        let repository = Repository::open(&repo).unwrap();
        let compare = |cx: &mut OperationContext<'_>| {
            diff(
                &repository,
                first_id.parse().unwrap(),
                next_id.parse().unwrap(),
                ArchiveDiffOptions {
                    table: None,
                    max_samples: 1,
                    comparison: Default::default(),
                },
                cx,
            )
        };
        let limits = OperationLimits::default();
        let mut complete = OperationContext::new(limits, &ZeroClock, &NeverCancelled).unwrap();
        complete.reserve_staging(17).unwrap();
        assert_eq!(compare(&mut complete).unwrap().rows.len(), 1);
        assert!(complete.work().staging_bytes > 17);
        let mut interrupted = OperationContext::new(
            OperationLimits {
                max_work: complete.work().work - 1,
                ..limits
            },
            &ZeroClock,
            &NeverCancelled,
        )
        .unwrap();
        interrupted.reserve_staging(17).unwrap();
        assert!(
            compare(&mut interrupted)
                .unwrap_err()
                .to_string()
                .contains("work")
        );
        assert_eq!(interrupted.work().staging_bytes, 17);
    }

    let outbox = temp.path().join("projection-outbox");
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&outbox).unwrap();
    let export_projection = |id: &str| {
        use bimv_core::{
            Repository,
            adapter::{Clock, NeverCancelled, OperationContext},
        };
        use bimv_editor_client::{EditTarget, EditorClient};
        use std::process::Stdio;

        struct ZeroClock;
        impl Clock for ZeroClock {
            fn now(&self) -> std::time::Duration {
                std::time::Duration::ZERO
            }
        }
        let source = Repository::open(&repo).unwrap();
        let target = EditTarget {
            project: source.project(),
            replica: source.physical_replica_id().unwrap(),
            branch: "main".into(),
        };
        drop(source);
        let mut child = Command::new(env!("CARGO_BIN_EXE_bimv"))
            .args([
                "serve-stdio",
                path(&repo),
                "--project",
                PROJECT,
                "--edit-branch",
                "main",
                "--projection-outbox",
                path(&outbox),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut client = EditorClient::connect(
            child.stdout.take().unwrap(),
            child.stdin.take().unwrap(),
            target,
        )
        .unwrap();
        let revision = id.parse().unwrap();
        let mut cx =
            OperationContext::new(Default::default(), &ZeroClock, &NeverCancelled).unwrap();
        let declaration = client
            .revision_declaration(revision, &mut cx)
            .unwrap()
            .unwrap();
        let receipt = client.export_projection(revision, declaration.id).unwrap();
        client.shutdown().unwrap();
        assert!(child.wait().unwrap().success());
        receipt
    };

    let floor = std::fs::read(&witness).unwrap();
    let args = ["bimopen", "archive", "diff", path(&repo), first_id, next_id];
    let report = ok(&args);
    let diff = &report["diff"];
    assert_eq!(
        diff["totals"],
        serde_json::json!({"added":0,"removed":0,"modified":1})
    );
    assert_eq!(diff["comparison"]["changes"], 2);
    assert_eq!(diff["by_table"]["elements"]["modified"], 1);
    assert_eq!(
        diff["table_inventory"]["removed"],
        serde_json::json!(["geometry_cache"])
    );
    assert_eq!(
        diff["rows"][0]["key"],
        serde_json::json!({"kind":"numeric","value":HIGH_TEXT})
    );
    assert_eq!(diff["rows"][0]["before_bytes"], 5);
    assert_eq!(diff["rows"][0]["after_bytes"], 6);
    assert_ne!(
        diff["rows"][0]["before_blob"],
        diff["rows"][0]["after_blob"]
    );
    let counts = ok(&[args.as_slice(), &["--limit", "0"]].concat());
    assert_eq!(counts["diff"]["selected_rows"], 1);
    assert_eq!(counts["diff"]["rows"], serde_json::json!([]));
    assert_eq!(counts["diff"]["truncated"], true);
    let filtered = ok(&[args.as_slice(), &["--table", "meta"]].concat());
    assert_eq!(filtered["diff"]["selected_rows"], 0);
    assert_eq!(filtered["diff"]["truncated"], false);
    assert_eq!(filtered["diff"]["totals"], diff["totals"]);
    fail(
        &[args.as_slice(), &["--table", "unknown"]].concat(),
        "unknown native archive table filter",
    );
    fail(
        &[args.as_slice(), &["--max-changes", "1"]].concat(),
        "change",
    );
    let identical = ok(&["bimopen", "archive", "diff", path(&repo), next_id, next_id]);
    assert_eq!(identical["diff"]["selected_rows"], 0);
    assert_eq!(identical["diff"]["table_inventory"], Value::Null);
    assert_eq!(std::fs::read(&witness).unwrap(), floor);

    for (id, payload, cache) in [
        (first_id, b"first".as_slice(), true),
        (next_id, b"second".as_slice(), false),
    ] {
        let destination = temp.path().join(id);
        let export = [
            "bimopen",
            "archive",
            "export",
            path(&repo),
            id,
            path(&destination),
        ];
        let entries_before = temp.path().read_dir().unwrap().count();
        fail(
            &[export.as_slice(), &["--single-pass", "--max-records", "6"]].concat(),
            "native record count",
        );
        assert!(!destination.exists());
        assert_eq!(temp.path().read_dir().unwrap().count(), entries_before);
        assert_eq!(std::fs::read(&witness).unwrap(), floor);
        let tight = [
            export.as_slice(),
            &[
                "--single-pass",
                "--max-key-bytes",
                "32",
                "--max-record-bytes",
                "32",
            ],
        ]
        .concat();
        assert_eq!(ok(&tight)["rows"], 7);
        fail(&export, "exist");
        let projection = export_projection(id);
        let projection_path = outbox.join(&projection.file);
        let receipt_path = outbox.join(format!("{id}.json"));
        std::fs::write(&receipt_path, serde_json::to_vec(&projection).unwrap()).unwrap();
        let detached = temp.path().join(format!("{id}.bpr"));
        let materialize = [
            "bimopen",
            "archive",
            "materialize",
            path(&projection_path),
            path(&detached),
            "--receipt",
            path(&receipt_path),
            "--project",
            PROJECT,
        ];
        let unexpected = bimv_core::ContentId::hash(b"unexpected detached transfer").to_string();
        fail(
            &[
                materialize.as_slice(),
                &["--expected-revision", &unexpected],
            ]
            .concat(),
            "expected revision",
        );
        fail(
            &[
                materialize.as_slice(),
                &["--expected-checksum", &unexpected],
            ]
            .concat(),
            "expected checksum",
        );
        assert!(!detached.exists());
        let checksum = projection.checksum.to_string();
        let materialize = [
            materialize.as_slice(),
            &["--expected-revision", id, "--expected-checksum", &checksum],
        ]
        .concat();
        if cache {
            let bytes = std::fs::read(&projection_path).unwrap();
            let position = bytes
                .windows(b"opaque-extra".len())
                .position(|window| window == b"opaque-extra")
                .unwrap();
            let mut corrupted = bytes.clone();
            corrupted[position] ^= 1;
            std::fs::write(&projection_path, corrupted).unwrap();
            fail(&materialize, "checksum");
            assert!(!detached.exists());
            std::fs::write(&projection_path, bytes).unwrap();
        }
        let materialized = ok(&materialize);
        assert_eq!(materialized["rows"], 7);
        assert_eq!(materialized["revision"], id);
        fail(&materialize, "exist");

        let restored = ReadOnlyDatabase::open(&destination).unwrap();
        let tx = restored.begin_read().unwrap();
        assert_eq!(
            tx.list_tables()
                .unwrap()
                .any(|table| table.name() == "geometry_cache"),
            cache
        );
        assert_eq!(tx.list_tables().unwrap().count(), if cache { 7 } else { 6 });
        assert_eq!(
            tx.open_table(META)
                .unwrap()
                .get("unknown_metadata")
                .unwrap()
                .unwrap()
                .value(),
            b"opaque-extra"
        );
        assert_eq!(
            tx.open_table(ELEMENTS)
                .unwrap()
                .get(HIGH)
                .unwrap()
                .unwrap()
                .value(),
            payload
        );
        assert_eq!(
            tx.open_table(BLOBS)
                .unwrap()
                .get(b"binary\0key".as_slice())
                .unwrap()
                .unwrap()
                .value(),
            b"blob\0bytes"
        );
        assert_eq!(
            tx.open_table(REFERENCES)
                .unwrap()
                .get("assets/missing.link")
                .unwrap()
                .unwrap()
                .value(),
            b"retained link"
        );
        drop(tx);
        drop(restored);
        use bimv_bimopen::native::archive2027::{ArchiveAdapter, ArchiveSource};
        use bimv_core::adapter::{
            Clock, IdentityKind, ModelAdapter, NeverCancelled, OperationContext, RecordAddressRef,
            RecordRef, ReferenceCoverage,
            conformance::{CheckResult, Fixture, RecordExpectation, check_source_case},
        };
        struct ZeroClock;
        impl Clock for ZeroClock {
            fn now(&self) -> std::time::Duration {
                std::time::Duration::ZERO
            }
        }
        let native = ArchiveSource::open(&destination, AdapterLimits::default()).unwrap();
        let adapter = ArchiveAdapter::default();
        let inventory = [if cache { 0x12 } else { 0x10 }, 0x1f];
        let id_bytes = HIGH.to_be_bytes();
        let version = 2027_u32.to_le_bytes();
        let rows = [
            ("bimv.table-inventory", b"".as_slice(), inventory.as_slice()),
            (
                "blobs",
                b"binary\0key".as_slice(),
                b"blob\0bytes".as_slice(),
            ),
            ("elements", id_bytes.as_slice(), payload),
            ("meta", b"format".as_slice(), b"bimopen".as_slice()),
            ("meta", b"format_version".as_slice(), version.as_slice()),
            ("meta", b"header".as_slice(), b"opaque-header".as_slice()),
            (
                "meta",
                b"unknown_metadata".as_slice(),
                b"opaque-extra".as_slice(),
            ),
            (
                "references",
                b"assets/missing.link".as_slice(),
                b"retained link".as_slice(),
            ),
        ];
        let expected = rows.map(|(namespace, key, value)| RecordExpectation {
            record: RecordRef {
                address: RecordAddressRef {
                    namespace: namespace.as_bytes(),
                    key,
                },
                value,
            },
            identity: IdentityKind::RepresentationOnly,
            reference_coverage: ReferenceCoverage::NotInspected,
            references: &[],
        });
        let fixture = Fixture {
            descriptor: adapter.descriptor(),
            records: &expected,
        };
        let mut cx =
            OperationContext::new(Default::default(), &ZeroClock, &NeverCancelled).unwrap();
        let conformance = check_source_case(&adapter, &native, &fixture, &mut cx).unwrap();
        assert_eq!(conformance.repeated_import, CheckResult::Passed);
        assert_eq!(conformance.identities, CheckResult::Passed);
        let native = ArchiveSource::open(&detached, AdapterLimits::default()).unwrap();
        let mut cx =
            OperationContext::new(Default::default(), &ZeroClock, &NeverCancelled).unwrap();
        let conformance = check_source_case(&adapter, &native, &fixture, &mut cx).unwrap();
        assert_eq!(conformance.repeated_import, CheckResult::Passed);
        assert_eq!(conformance.identities, CheckResult::Passed);
    }
    assert_eq!(std::fs::read(&old_file).unwrap(), original);

    ok(&["branch", path(&repo), "documents"]);
    let opaque = temp.path().join("unrelated.txt");
    std::fs::write(&opaque, "Project notes").unwrap();
    let saved = ok(&[
        "opaque",
        "save",
        path(&repo),
        path(&opaque),
        "--branch",
        "documents",
        "--transaction",
        "44444444444444444444444444444444",
    ]);
    let unrelated = saved["receipt"]["revision"].as_str().unwrap();
    let before_comparison = std::fs::read(&witness).unwrap();
    for (before, after) in [(first_id, unrelated), (unrelated, first_id)] {
        fail(
            &[
                "bimopen",
                "archive",
                "diff",
                path(&repo),
                before,
                after,
                "--max-record-checks",
                "1",
            ],
            "revisions are not native 2027 archives",
        );
    }
    assert_eq!(std::fs::read(&witness).unwrap(), before_comparison);
}

#[test]
fn native_2027_replacement_replays_at_the_explicit_row_limit() {
    use redb::{Database, TableDefinition};

    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let before = temp.path().join("before.bpr");
    let after = temp.path().join("after.bpr");
    for (archive, byte) in [(&before, 1_u8), (&after, 2)] {
        let db = Database::create(archive).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut meta = tx
                .open_table(TableDefinition::<&str, &[u8]>::new("meta"))
                .unwrap();
            meta.insert("format", b"bimopen".as_slice()).unwrap();
            meta.insert("format_version", 2027_u32.to_le_bytes().as_slice())
                .unwrap();
            meta.insert("header", [byte].as_slice()).unwrap();
            let mut elements = tx
                .open_table(TableDefinition::<u64, &[u8]>::new("elements"))
                .unwrap();
            for id in 1..=96 {
                elements.insert(id, [byte].as_slice()).unwrap();
            }
            tx.open_table(TableDefinition::<u64, &[u8]>::new("types"))
                .unwrap();
            tx.open_table(TableDefinition::<u64, &[u8]>::new("views"))
                .unwrap();
        }
        tx.commit().unwrap();
    }
    ok(&["init", path(&repo), "--project", PROJECT]);
    let first = ok(&[
        "bimopen",
        "archive",
        "import",
        path(&repo),
        path(&before),
        "--transaction",
        "11111111111111111111111111111111",
        "--max-records",
        "99",
    ]);
    let update = [
        "bimopen",
        "archive",
        "import",
        path(&repo),
        path(&after),
        "--transaction",
        "22222222222222222222222222222222",
        "--max-records",
        "99",
        "--expected-head",
        first["revision"].as_str().unwrap(),
        "--max-spool-bytes",
        "8192",
    ];
    let second = ok(&update);
    let retry = ok(&update);
    assert_eq!(retry["revision"], second["revision"]);
    assert_eq!(retry["receipt"]["replayed"], true);
}

#[test]
fn archive_reports_unsupported_native_table_before_changing_history() {
    use redb::{Database, TableDefinition};

    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let source = temp.path().join("model.bpr");
    let db = Database::create(&source).unwrap();
    let tx = db.begin_write().unwrap();
    {
        let mut meta = tx
            .open_table(TableDefinition::<&str, &[u8]>::new("meta"))
            .unwrap();
        meta.insert("format", b"bimopen".as_slice()).unwrap();
        meta.insert("format_version", 2027_u32.to_le_bytes().as_slice())
            .unwrap();
        meta.insert("header", b"opaque-header".as_slice()).unwrap();
        for table in ["elements", "types", "views"] {
            tx.open_table(TableDefinition::<u64, &[u8]>::new(table))
                .unwrap();
        }
        tx.open_table(TableDefinition::<&str, &[u8]>::new("design_options"))
            .unwrap();
    }
    tx.commit().unwrap();
    drop(db);

    let original = std::fs::read(&source).unwrap();
    ok(&["init", path(&repo), "--project", PROJECT]);
    let witness = repo.join(".bimv-storage/witness.json");
    let before = std::fs::read(&witness).unwrap();
    fail(
        &[
            "bimopen",
            "archive",
            "import",
            path(&repo),
            path(&source),
            "--transaction",
            "11111111111111111111111111111111",
        ],
        "unsupported native 2027 table: \"design_options\"",
    );
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(std::fs::read(&witness).unwrap(), before);
}

#[test]
fn archive_preserves_empty_and_populated_document_slots_across_revisions() {
    use redb::{
        Database, ReadOnlyDatabase, ReadableDatabase, ReadableTableMetadata, TableDefinition,
        TableHandle,
    };
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let source = temp.path().join("source.bpr");
    let restored = temp.path().join("restored.bpr");
    let db = Database::create(&source).unwrap();
    let tx = db.begin_write().unwrap();
    {
        let mut meta = tx
            .open_table(TableDefinition::<&str, &[u8]>::new("meta"))
            .unwrap();
        meta.insert("format", b"bimopen".as_slice()).unwrap();
        meta.insert("format_version", 2027_u32.to_le_bytes().as_slice())
            .unwrap();
        meta.insert("header", b"opaque-header".as_slice()).unwrap();
        for table in ["elements", "types", "views"] {
            tx.open_table(TableDefinition::<u64, &[u8]>::new(table))
                .unwrap();
        }
    }
    tx.commit().unwrap();
    drop(db);
    ok(&["init", path(&repo), "--project", PROJECT]);
    let first = ok(&[
        "bimopen",
        "archive",
        "import",
        path(&repo),
        path(&source),
        "--transaction",
        "11111111111111111111111111111111",
    ]);
    let first_id = first["revision"].as_str().unwrap();
    let db = Database::open(&source).unwrap();
    let tx = db.begin_write().unwrap();
    const EMPTY: TableDefinition<u64, &[u8]> = TableDefinition::new("empty_document_slot");
    const DATA: TableDefinition<u64, &[u8]> = TableDefinition::new("populated_document_slot");
    let payload = b"\0slot bytes\xff";
    tx.open_table(EMPTY).unwrap();
    tx.open_table(DATA)
        .unwrap()
        .insert(0, payload.as_slice())
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    let next = ok(&[
        "bimopen",
        "archive",
        "import",
        path(&repo),
        path(&source),
        "--expected-head",
        first_id,
        "--transaction",
        "22222222222222222222222222222222",
    ]);
    let next_id = next["revision"].as_str().unwrap();
    let report = ok(&[
        "bimopen",
        "archive",
        "diff",
        path(&repo),
        first_id,
        next_id,
        "--table",
        "populated_document_slot",
    ]);
    assert_eq!(
        report["diff"]["table_inventory"]["added"],
        serde_json::json!(["empty_document_slot", "populated_document_slot"])
    );
    assert_eq!(report["diff"]["selected_rows"], 1);
    assert_eq!(
        report["diff"]["rows"][0]["key"],
        serde_json::json!({"kind":"numeric","value":"0"})
    );
    ok(&[
        "bimopen",
        "archive",
        "export",
        path(&repo),
        next_id,
        path(&restored),
    ]);
    let output = ReadOnlyDatabase::open(restored).unwrap();
    let tx = output.begin_read().unwrap();
    assert_eq!(tx.open_table(EMPTY).unwrap().len().unwrap(), 0);
    assert_eq!(
        tx.open_table(DATA)
            .unwrap()
            .get(0)
            .unwrap()
            .unwrap()
            .value(),
        payload
    );
    assert_eq!(
        tx.list_tables()
            .unwrap()
            .filter(|table| table.name().ends_with("_document_slot"))
            .count(),
        2
    );
}
