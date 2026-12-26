// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};
const PROJECT: &str = "11111111111111111111111111111111";
const ORIGIN_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ORIGIN_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap()
}
fn ok(args: &[&str]) -> Value {
    let o = call(args);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(o.stderr.is_empty());
    serde_json::from_slice::<Value>(&o.stdout).unwrap()["result"].clone()
}
fn fail(args: &[&str]) -> Value {
    let o = call(args);
    assert!(!o.status.success());
    assert!(o.stdout.is_empty());
    let v: Value = serde_json::from_slice(&o.stderr).unwrap();
    assert_eq!(v["ok"], false);
    v
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}
fn tx(n: u128) -> String {
    format!("{n:032x}")
}
fn init(root: &Path, name: &str, n: u128) -> PathBuf {
    let repo = root.join(name);
    ok(&["init", p(&repo), "--project", PROJECT]);
    ok(&["exchange", "init", p(&repo), "--transaction", &tx(n)]);
    repo
}
fn catalog(repo: &Path) -> Value {
    ok(&["exchange", "list", p(repo)])
}
fn catalog_head(repo: &Path) -> String {
    catalog(repo)["catalog"]["head"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn draft(repo: &Path, branch: &str, n: u128, expected: Option<&str>, object: u128) -> String {
    let request = repo.parent().unwrap().join(format!("request-{n}.json"));
    std::fs::write(&request,serde_json::to_vec(&json!({"branch":branch,"transaction":tx(n),"expected_head":expected,"message":"Local draft","changes":[{"element":tx(object),"expected":null,"value":[object as u8]}]})).unwrap()).unwrap();
    ok(&["commit", p(repo), "--request", p(&request)])["revision"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn publish(repo: &Path, branch: &str, origin: &str, head: &str, n: u128) -> Value {
    ok(&[
        "exchange",
        "publish",
        p(repo),
        "--branch",
        branch,
        "--origin",
        origin,
        "--expected-head",
        head,
        "--expected-catalog-head",
        &catalog_head(repo),
        "--transaction",
        &tx(n),
    ])
}
fn export(repo: &Path, file: &Path) -> Value {
    ok(&["exchange", "export", p(repo), p(file)])
}
fn import(repo: &Path, file: &Path, n: u128) -> Value {
    ok(&[
        "exchange",
        "import",
        p(repo),
        p(file),
        "--expected-catalog-head",
        &catalog_head(repo),
        "--transaction",
        &tx(n),
    ])
}
#[test]
fn bundle_object_limit_identifies_the_explicit_budget_without_publishing() {
    let temp = tempfile::tempdir().unwrap();
    let a = init(temp.path(), "a", 900);
    let b = init(temp.path(), "b", 901);
    let request = temp.path().join("commit.json");
    std::fs::write(
        &request,
        serde_json::to_vec(&json!({
            "branch": "main", "transaction": tx(1), "expected_head": null,
            "message": "Large object",
            "changes": [{"element": tx(1), "expected": null, "value": vec![0u8; 4096]}]
        }))
        .unwrap(),
    )
    .unwrap();
    let committed = ok(&["commit", p(&a), "--request", p(&request)]);
    let head = committed["revision"].as_str().unwrap();
    publish(&a, "main", ORIGIN_A, head, 910);
    let file = temp.path().join("transfer.bundle");

    let export_error = fail(&[
        "exchange",
        "export",
        p(&a),
        p(&file),
        "--max-object-bytes",
        "2048",
    ]);
    assert!(
        export_error["error"]
            .as_str()
            .unwrap()
            .contains("2048 bytes (--max-object-bytes)"),
        "{export_error}"
    );
    assert!(!file.exists());
    export(&a, &file);

    let before = catalog(&b);
    let head = catalog_head(&b);
    let transaction = tx(920);
    let bounded_import = [
        "exchange",
        "import",
        p(&b),
        p(&file),
        "--expected-catalog-head",
        &head,
        "--transaction",
        &transaction,
        "--max-object-bytes",
        "2048",
    ];
    let wrong_checksum = "00".repeat(32);
    let mismatch = fail(
        &[
            bounded_import.as_slice(),
            &["--expected-bundle", &wrong_checksum],
        ]
        .concat(),
    );
    assert!(
        mismatch["error"]
            .as_str()
            .unwrap()
            .ends_with("unexpected exchange bundle checksum")
    );
    let import_error = fail(&bounded_import);
    assert!(
        import_error["error"]
            .as_str()
            .unwrap()
            .contains("2048 bytes (--max-object-bytes)"),
        "{import_error}"
    );
    assert_eq!(catalog(&b), before);
    assert_eq!(
        import(&b, &file, 920)["exchange"]["advertisements_added"],
        1
    );
}

#[test]
fn two_replicas_forward_stable_advertisements_without_moving_model_heads() {
    let temp = tempfile::tempdir().unwrap();
    let a = init(temp.path(), "a", 900);
    let b = init(temp.path(), "b", 901);
    let a_head = draft(&a, "main", 1, None, 1);
    let a_pub = publish(&a, "main", ORIGIN_A, &a_head, 910);
    let a_id = a_pub["advertisement_id"].as_str().unwrap();
    let before = catalog(&a);
    assert_eq!(before["advertisements"][0]["received_ref"], Value::Null);
    assert_eq!(before["origins_are_claimed"], true);
    assert_eq!(before["verified_user_identity"], false);
    let first = temp.path().join("first.bundle");
    export(&a, &first);
    let bytes = std::fs::read(&first).unwrap();
    fail(&["exchange", "export", p(&a), p(&first)]);
    assert_eq!(std::fs::read(&first).unwrap(), bytes);
    let imported = import(&b, &first, 920);
    assert_eq!(imported["exchange"]["advertisements_added"], 1);
    assert_eq!(imported["model_branches_updated"], false);
    assert!(ok(&["head", p(&b)])["head"].is_null());
    let received = format!("received/{a_id}");
    assert_eq!(ok(&["head", p(&b), "--branch", &received])["head"], a_head);
    let b_ads = catalog(&b);
    assert_eq!(b_ads["advertisements"][0]["id"], a_id);
    assert_eq!(
        b_ads["advertisements"][0]["advertisement"],
        before["advertisements"][0]["advertisement"]
    );
    assert_eq!(b_ads["advertisements"][0]["received_ref"], received);
    ok(&["branch", p(&b), "contribution", "--from", &a_head]);
    let b_head = draft(&b, "contribution", 2, Some(&a_head), 2);
    let b_pub = publish(&b, "contribution", ORIGIN_B, &b_head, 930);
    let b_id = b_pub["advertisement_id"].as_str().unwrap();
    let back = temp.path().join("back.bundle");
    export(&b, &back);
    import(&a, &back, 940);
    assert_eq!(ok(&["head", p(&a)])["head"], a_head);
    assert_eq!(
        ok(&["head", p(&a), "--branch", &format!("received/{b_id}")])["head"],
        b_head
    );
    assert_eq!(ok(&["get", p(&a), &b_head, &tx(1)])["value"], json!([1]));
    assert_eq!(ok(&["get", p(&a), &b_head, &tx(2)])["value"], json!([2]));
    let a_catalog = catalog_head(&a);
    let b_catalog = catalog_head(&b);
    for index in 0..3 {
        let file = temp.path().join(format!("round-{index}-a"));
        export(&a, &file);
        assert_eq!(
            import(&b, &file, 950 + index * 2)["exchange"]["advertisements_added"],
            0
        );
        let file = temp.path().join(format!("round-{index}-b"));
        export(&b, &file);
        assert_eq!(
            import(&a, &file, 951 + index * 2)["exchange"]["advertisements_added"],
            0
        );
        assert_eq!(catalog_head(&a), a_catalog);
        assert_eq!(catalog_head(&b), b_catalog);
    }
    assert_eq!(catalog(&a)["catalog"]["advertisements"], 2);
    assert_eq!(catalog(&b)["catalog"]["advertisements"], 2);
    assert_eq!(ok(&["head", p(&a)])["head"], a_head);
    assert!(ok(&["head", p(&b)])["head"].is_null());
    ok(&["verify", p(&a)]);
    ok(&["verify", p(&b)]);
}
#[test]
fn empty_observations_pagination_and_explicit_initialization_are_bounded() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    ok(&["init", p(&repo), "--project", PROJECT]);
    fail(&["exchange", "list", p(&repo)]);
    ok(&["exchange", "init", p(&repo), "--transaction", &tx(900)]);
    let head = catalog_head(&repo);
    let publication = ok(&[
        "exchange",
        "publish",
        p(&repo),
        "--origin",
        ORIGIN_A,
        "--expected-empty",
        "--expected-catalog-head",
        &head,
        "--transaction",
        &tx(910),
    ]);
    assert!(publication["publication"]["advertisement"]["head"].is_null());
    let unchanged = catalog_head(&repo);
    // No advertised model head can be inferred from a missing CLI guard.
    fail(&[
        "exchange",
        "publish",
        p(&repo),
        "--origin",
        ORIGIN_B,
        "--expected-catalog-head",
        &unchanged,
        "--transaction",
        &tx(911),
    ]);
    assert_eq!(catalog_head(&repo), unchanged);
    let model = draft(&repo, "main", 1, None, 1);
    publish(&repo, "main", ORIGIN_A, &model, 912);
    let page = ok(&["exchange", "list", p(&repo), "--limit", "1"]);
    assert_eq!(page["advertisements"].as_array().unwrap().len(), 1);
    let next = page["next"].as_str().unwrap();
    let second = ok(&[
        "exchange",
        "list",
        p(&repo),
        "--after",
        next,
        "--limit",
        "1",
    ]);
    assert_eq!(second["advertisements"].as_array().unwrap().len(), 1);
    assert_ne!(
        page["advertisements"][0]["id"],
        second["advertisements"][0]["id"]
    );
    assert!(second["next"].is_null());
    fail(&["exchange", "list", p(&repo), "--limit", "0"]);
    fail(&["exchange", "list", p(&repo), "--limit", "1001"]);
}
#[test]
fn occupied_received_aliases_bad_checksums_and_bundle_quotas_leave_target_unchanged() {
    let temp = tempfile::tempdir().unwrap();
    let a = init(temp.path(), "a", 900);
    let b = init(temp.path(), "b", 901);
    let model = draft(&a, "main", 1, None, 1);
    let publication = publish(&a, "main", ORIGIN_A, &model, 910);
    let id = publication["advertisement_id"].as_str().unwrap();
    let file = temp.path().join("transfer");
    let bundle = export(&a, &file);
    let head = catalog_head(&b);
    fail(&[
        "exchange",
        "import",
        p(&b),
        p(&file),
        "--expected-catalog-head",
        &head,
        "--transaction",
        &tx(920),
        "--expected-bundle",
        &"00".repeat(32),
    ]);
    fail(&[
        "exchange",
        "import",
        p(&b),
        p(&file),
        "--expected-catalog-head",
        &head,
        "--transaction",
        &tx(920),
        "--max-bundle-bytes",
        "1",
    ]);
    assert_eq!(catalog_head(&b), head);
    assert!(ok(&["head", p(&b)])["head"].is_null());
    ok(&["branch", p(&b), &format!("received/{id}")]);
    fail(&[
        "exchange",
        "import",
        p(&b),
        p(&file),
        "--expected-catalog-head",
        &head,
        "--transaction",
        &tx(920),
    ]);
    assert_eq!(catalog_head(&b), head);
    assert!(ok(&["head", p(&b)])["head"].is_null());
    let c = init(temp.path(), "c", 902);
    let old = catalog_head(&c);
    let checksum = bundle["bundle"]["checksum"].as_str().unwrap();
    ok(&[
        "exchange",
        "import",
        p(&c),
        p(&file),
        "--expected-catalog-head",
        &old,
        "--transaction",
        &tx(921),
        "--expected-bundle",
        checksum,
    ]);
    let after = catalog_head(&c);
    // The exact original request retries without creating a new catalog revision.
    ok(&[
        "exchange",
        "import",
        p(&c),
        p(&file),
        "--expected-catalog-head",
        &old,
        "--transaction",
        &tx(921),
        "--expected-bundle",
        checksum,
    ]);
    assert_eq!(catalog_head(&c), after);
}
#[test]
fn truncated_and_wrong_project_transfers_never_update_local_branches() {
    let temp = tempfile::tempdir().unwrap();
    let a = init(temp.path(), "a", 900);
    let model = draft(&a, "main", 1, None, 1);
    publish(&a, "main", ORIGIN_A, &model, 910);
    let file = temp.path().join("transfer");
    export(&a, &file);
    let b = init(temp.path(), "b", 901);
    let head = catalog_head(&b);
    let truncated = temp.path().join("truncated");
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&truncated, &bytes[..bytes.len() / 2]).unwrap();
    fail(&[
        "exchange",
        "import",
        p(&b),
        p(&truncated),
        "--expected-catalog-head",
        &head,
        "--transaction",
        &tx(920),
    ]);
    assert_eq!(catalog_head(&b), head);
    let foreign = temp.path().join("foreign");
    ok(&[
        "init",
        p(&foreign),
        "--project",
        "22222222222222222222222222222222",
    ]);
    ok(&["exchange", "init", p(&foreign), "--transaction", &tx(902)]);
    let foreign_head = catalog_head(&foreign);
    fail(&[
        "exchange",
        "import",
        p(&foreign),
        p(&file),
        "--expected-catalog-head",
        &foreign_head,
        "--transaction",
        &tx(921),
    ]);
    assert_eq!(catalog_head(&foreign), foreign_head);
    assert!(ok(&["head", p(&foreign)])["head"].is_null());
}
#[test]
fn historical_publication_retries_and_unknown_matching_aliases_are_distinct() {
    let temp = tempfile::tempdir().unwrap();
    let a = init(temp.path(), "a", 900);
    let b = init(temp.path(), "b", 901);
    let model = draft(&a, "main", 1, None, 1);
    let original_catalog = catalog_head(&a);
    let first = publish(&a, "main", ORIGIN_A, &model, 910);
    let id = first["advertisement_id"].as_str().unwrap();
    let later = draft(&a, "main", 2, Some(&model), 2);
    publish(&a, "main", ORIGIN_A, &later, 911);
    let latest = catalog_head(&a);
    let replay = ok(&[
        "exchange",
        "publish",
        p(&a),
        "--origin",
        ORIGIN_A,
        "--expected-head",
        &model,
        "--expected-catalog-head",
        &original_catalog,
        "--transaction",
        &tx(910),
    ]);
    assert_eq!(replay["advertisement_id"], id);
    assert_eq!(replay["publication"]["receipt"]["replayed"], true);
    assert_eq!(catalog_head(&a), latest);
    assert_eq!(ok(&["head", p(&a)])["head"], later);
    let file = temp.path().join("transfer");
    export(&a, &file);
    // Identical model history is not a retained advertisement-to-reference mapping.
    assert_eq!(draft(&b, "main", 1, None, 1), model);
    ok(&["branch", p(&b), &format!("received/{id}"), "--from", &model]);
    let before = catalog_head(&b);
    fail(&[
        "exchange",
        "import",
        p(&b),
        p(&file),
        "--expected-catalog-head",
        &before,
        "--transaction",
        &tx(920),
    ]);
    assert_eq!(catalog_head(&b), before);
    assert_eq!(ok(&["head", p(&b)])["head"], model);
}
#[test]
fn occupied_catalog_and_reserved_advertisements_are_never_adopted_implicitly() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    ok(&["init", p(&repo), "--project", PROJECT]);
    let model = draft(&repo, "main", 1, None, 1);
    ok(&["branch", p(&repo), "exchange/catalog", "--from", &model]);
    fail(&["exchange", "init", p(&repo), "--transaction", &tx(900)]);
    assert_eq!(
        ok(&["head", p(&repo), "--branch", "exchange/catalog"])["head"],
        model
    );
    let valid = init(temp.path(), "valid", 901);
    let initial = catalog_head(&valid);
    fail(&[
        "exchange",
        "publish",
        p(&valid),
        "--branch",
        "exchange/catalog",
        "--origin",
        ORIGIN_A,
        "--expected-head",
        &initial,
        "--expected-catalog-head",
        &initial,
        "--transaction",
        &tx(910),
    ]);
    assert_eq!(catalog_head(&valid), initial);
}
#[test]
fn offline_native_branch_can_be_reviewed_integrated_and_exported_without_losing_unknown_data() {
    use bimv_bimopen::{AdapterLimits, NativeSnapshot, RecordKey, native};
    fn element(id: u64, value: u8) -> Vec<u8> {
        let mut bytes = vec![1, 0x82, 0xa2, b'i', b'd', 0xcf];
        bytes.extend(id.to_be_bytes());
        bytes.extend([0xa1, b'x', 0xcc, value]);
        bytes
    }
    let temp = tempfile::tempdir().unwrap();
    let a = init(temp.path(), "a", 900);
    let b = init(temp.path(), "b", 901);
    let mut base = NativeSnapshot::default();
    for (key, value) in [
        (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
        (
            RecordKey::Meta("version".into()),
            2_u32.to_le_bytes().to_vec(),
        ),
        (
            RecordKey::Meta("header".into()),
            vec![0x81, 0xa1, b'x', 0xc4, 3, 0, 128, 255],
        ),
        (
            RecordKey::Meta("unknown_metadata".into()),
            vec![255, 0, 128, 1],
        ),
        (RecordKey::Blob(vec![0, 255]), vec![255, 0, 128, 2]),
        (RecordKey::Family(99), vec![255, 0, 128, 3]),
        (RecordKey::Element(1), element(1, 1)),
        (RecordKey::Element(2), element(2, 1)),
    ] {
        base.records.insert(key, value);
    }
    let source = temp.path().join("base.bimopen");
    native::write_new(&base, &source, AdapterLimits::default()).unwrap();
    let original_bytes = std::fs::read(&source).unwrap();
    let baseline = ok(&["bimopen", "import", p(&a), p(&source)])["import"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    publish(&a, "main", ORIGIN_A, &baseline, 910);
    let seed = temp.path().join("seed.bundle");
    export(&a, &seed);
    import(&b, &seed, 920);
    assert!(ok(&["head", p(&b)])["head"].is_null());
    ok(&["branch", p(&b), "proposal", "--from", &baseline]);
    let mut ours = base.clone();
    ours.records.insert(RecordKey::Element(1), element(1, 2));
    let ours_file = temp.path().join("ours.bimopen");
    native::write_new(&ours, &ours_file, AdapterLimits::default()).unwrap();
    let ours = ok(&["bimopen", "import", p(&a), p(&ours_file)])["import"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut theirs = base.clone();
    theirs.records.insert(RecordKey::Element(2), element(2, 3));
    let theirs_file = temp.path().join("theirs.bimopen");
    native::write_new(&theirs, &theirs_file, AdapterLimits::default()).unwrap();
    let theirs = ok(&[
        "bimopen",
        "import",
        p(&b),
        p(&theirs_file),
        "--branch",
        "proposal",
    ])["import"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    publish(&b, "proposal", ORIGIN_B, &theirs, 930);
    let response = temp.path().join("response.bundle");
    export(&b, &response);
    import(&a, &response, 940);
    assert_eq!(ok(&["head", p(&a)])["head"], ours);
    ok(&[
        "bimopen",
        "integrate",
        "start",
        p(&a),
        "review",
        "--base",
        &baseline,
        "--ours",
        &ours,
        "--theirs",
        &theirs,
        "--expected-target-head",
        &ours,
        "--transaction",
        &tx(950),
    ]);
    let inspection = ok(&["bimopen", "integrate", "inspect", p(&a), "review"]);
    assert_eq!(inspection["conflict_count"], 0);
    assert_eq!(inspection["inspection"]["unresolved"], 0);
    assert_eq!(inspection["inspection"]["candidate_available"], true);
    let workspace = inspection["inspection"]["workspace_head"].as_str().unwrap();
    fail(&[
        "bimopen",
        "integrate",
        "finalize",
        p(&a),
        "review",
        "--expected-head",
        workspace,
        "--transaction",
        &tx(951),
    ]);
    assert_eq!(ok(&["head", p(&a)])["head"], ours);
    let finalized = ok(&[
        "bimopen",
        "integrate",
        "finalize",
        p(&a),
        "review",
        "--expected-head",
        workspace,
        "--transaction",
        &tx(951),
        "--allow-unvalidated",
    ]);
    assert_eq!(finalized["integration"]["semantically_validated"], false);
    let result = finalized["integration"]["target"]["revision"]
        .as_str()
        .unwrap();
    let output = temp.path().join("integrated.bimopen");
    ok(&["bimopen", "export", p(&a), result, p(&output)]);
    let exported = native::read_exported_copy(&output, AdapterLimits::default()).unwrap();
    let mut expected = base;
    expected
        .records
        .insert(RecordKey::Element(1), element(1, 2));
    expected
        .records
        .insert(RecordKey::Element(2), element(2, 3));
    assert_eq!(exported, expected);
    assert_eq!(
        exported.records[&RecordKey::Meta("version".into())],
        2_u32.to_le_bytes()
    );
    assert_eq!(std::fs::read(source).unwrap(), original_bytes);
    assert!(ok(&["head", p(&b)])["head"].is_null());
    assert_eq!(ok(&["head", p(&b), "--branch", "proposal"])["head"], theirs);
    ok(&["verify", p(&a)]);
    ok(&["verify", p(&b)]);
}

#[test]
fn cli_publication_batch_requires_explicit_heads_and_replays_one_catalog_revision() {
    let temp = tempfile::tempdir().unwrap();
    let repo = init(temp.path(), "repo", 900);
    let initial_catalog = catalog_head(&repo);
    let head = draft(&repo, "main", 1, None, 1);
    let file = temp.path().join("observations.json");
    let transaction = tx(910);
    let args = [
        "exchange",
        "publish-batch",
        p(&repo),
        "--observations",
        p(&file),
        "--expected-catalog-head",
        &initial_catalog,
        "--transaction",
        &transaction,
    ];
    let write = |observations: Value| {
        std::fs::write(&file, serde_json::to_vec(&observations).unwrap()).unwrap();
    };
    write(json!([{"branch":"main", "origin":ORIGIN_A}]));
    fail(&args);
    assert_eq!(catalog_head(&repo), initial_catalog);
    write(json!([
        {"branch":"main", "origin":ORIGIN_A, "expected_head":head},
        {"branch":"main", "origin":ORIGIN_B, "expected_head":null}
    ]));
    fail(&args);
    assert_eq!(catalog_head(&repo), initial_catalog);
    write(json!([
        {"branch":"main", "origin":ORIGIN_A, "expected_head":head},
        {"branch":"main", "origin":ORIGIN_B, "expected_head":head}
    ]));
    let published = ok(&args);
    assert_eq!(published["publication"]["catalog"]["advertisements"], 2);
    assert_eq!(published["advertisement_ids"].as_array().unwrap().len(), 2);
    assert_eq!(published["publication"]["receipt"]["replayed"], false);
    assert_eq!(published["verified_user_identity"], false);
    let retry = ok(&args);
    assert_eq!(retry["publication"]["receipt"]["replayed"], true);
    assert_eq!(retry["advertisement_ids"], published["advertisement_ids"]);
    assert_eq!(
        catalog_head(&repo),
        published["publication"]["receipt"]["revision"]
    );
}
