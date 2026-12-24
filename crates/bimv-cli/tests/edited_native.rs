// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Real opt-in edited commands preserve raw bytes, scoped findings and exact history.
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey, native,
    repository::{ImportRequest, import_snapshot, load_snapshot},
};
use bimv_core::{
    ContentId, MaintenanceLimits, ProjectId, RebaseOperationId, Repository, TransactionId,
    rebase_data::{self, RebaseMode, RebasePlan},
    ref_event::RefOnto,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
fn tx(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}
fn cid(v: &Value) -> ContentId {
    serde_json::from_value(v.clone()).unwrap()
}
fn call(args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap()
}
fn ok(args: &[String]) -> Value {
    let out = call(args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true);
    v["result"].clone()
}
fn fail(args: &[String], expected: &str) {
    let out = call(args);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains(expected), "{error}");
}
fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).into()).collect()
}
fn pack(bytes: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => bytes.push(0xc0),
        Value::Bool(v) => bytes.push(if *v { 0xc3 } else { 0xc2 }),
        Value::Number(v) => {
            bytes.push(0xcf);
            bytes.extend(v.as_u64().unwrap().to_be_bytes());
        }
        Value::String(v) => {
            bytes.push(0xdb);
            bytes.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            bytes.extend(v.as_bytes());
        }
        Value::Array(v) => {
            bytes.push(0xdd);
            bytes.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            for item in v {
                pack(bytes, item);
            }
        }
        Value::Object(v) => {
            bytes.push(0xdf);
            bytes.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            for (k, v) in v {
                pack(bytes, &Value::String(k.clone()));
                pack(bytes, v);
            }
        }
    }
}
fn raw(v: Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    pack(&mut bytes, &v);
    bytes
}
fn element(id: u64, kind: &str, mut fields: Value) -> Vec<u8> {
    fields["id"] = json!(id);
    fields["element"] = json!(kind);
    let mut bytes = vec![1];
    pack(&mut bytes, &fields);
    bytes
}
fn wall(marker: u8) -> Vec<u8> {
    element(
        7,
        "Wall",
        json!({"wall_type":2,"base_level":1,"top":{"Height":3},"x":marker,"unknown":[0,255]}),
    )
}
fn snapshot(marker: u8) -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (
                RecordKey::Meta("header".into()),
                raw(json!({"format":"bimopen","version":1,"pinned":[7]})),
            ),
            (RecordKey::Element(1), element(1, "Level", json!({}))),
            (RecordKey::Type(2), element(2, "WallType", json!({}))),
            (RecordKey::Type(3), element(3, "OpeningType", json!({}))),
            (RecordKey::Element(7), wall(marker)),
            (
                RecordKey::Element(8),
                element(8, "Opening", json!({"opening_type":3,"host":7})),
            ),
            (RecordKey::Blob(vec![0, 255]), vec![255, 0xc1]),
        ]
        .into(),
    }
}
fn imported(
    repo: &mut Repository,
    s: &NativeSnapshot,
    branch: &str,
    head: Option<ContentId>,
    n: u8,
) -> ContentId {
    import_snapshot(
        repo,
        s,
        &ImportRequest {
            branch: branch.into(),
            expected_head: head,
            transaction: tx(n),
            message: format!("Edited subprocess source {n}"),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap()
}
struct Fixture {
    repository: PathBuf,
    base: ContentId,
    ours: ContentId,
    theirs: ContentId,
    directory: tempfile::TempDir,
}
impl Fixture {
    fn new(dirty: bool) -> Self {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp");
        fs::create_dir_all(&parent).unwrap();
        let mut builder = tempfile::Builder::new();
        builder.prefix("edited-native-cli-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(parent).unwrap();
        let repository = directory.path().join("repository");
        let mut repo = Repository::create(&repository, ProjectId::from_bytes([163; 16])).unwrap();
        let state = |n| {
            let mut s = snapshot(n);
            if dirty {
                s.records.insert(RecordKey::Journal(7), Vec::new());
            }
            s
        };
        let base = imported(&mut repo, &state(0), "main", None, 1);
        repo.create_branch("alternate", Some(base)).unwrap();
        let ours = imported(&mut repo, &state(1), "main", Some(base), 2);
        let theirs = imported(&mut repo, &state(2), "alternate", Some(base), 3);
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repo.upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        drop(repo);
        Self {
            repository,
            base,
            ours,
            theirs,
            directory,
        }
    }
    fn integration(&self, op: &str, extra: &[&str]) -> Vec<String> {
        let mut a = args(&[
            "bimopen",
            "integrate",
            "--edited",
            op,
            path(&self.repository),
            "edited-workspace",
        ]);
        a.extend(extra.iter().map(|s| (*s).into()));
        a
    }
    fn start(&self) -> ContentId {
        cid(&ok(&self.integration(
            "start",
            &[
                "--base",
                &self.base.to_string(),
                "--ours",
                &self.ours.to_string(),
                "--theirs",
                &self.theirs.to_string(),
                "--expected-target-head",
                &self.ours.to_string(),
                "--transaction",
                &tx(10).to_string(),
            ],
        ))["receipt"]["revision"])
    }
    fn inspect(&self) -> Value {
        ok(&self.integration("inspect", &[]))
    }
    fn conflict(&self) -> ContentId {
        cid(&self.inspect()["inspection"]["plan"]["conflicts"][0]["id"])
    }
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.directory.path().join(name);
        fs::write(&p, bytes).unwrap();
        p
    }
    fn edited_inputs(&self, marker: u8) -> (PathBuf, PathBuf) {
        (
            self.write("key.json", br#"{"type":"7"}"#),
            self.write("edited.raw", &wall(marker)),
        )
    }
    fn resolve_args(
        &self,
        head: ContentId,
        conflict: ContentId,
        key: &Path,
        raw: &Path,
    ) -> Vec<String> {
        self.integration(
            "resolve",
            &[
                "--expected-head",
                &head.to_string(),
                "--conflict",
                &conflict.to_string(),
                "--choice",
                "edited",
                "--record-key-json",
                path(key),
                "--raw-file",
                path(raw),
                "--transaction",
                &tx(20).to_string(),
            ],
        )
    }
    fn unchanged(&self) -> (Vec<u8>, Vec<u8>) {
        let repo = Repository::open(&self.repository).unwrap();
        let mut backup = Vec::new();
        repo.write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        (
            backup,
            fs::read(self.repository.join(".bimv-storage/witness.json")).unwrap(),
        )
    }
    fn rebase_start(&self, profile: u16) -> ContentId {
        let project = ProjectId::from_bytes([163; 16]);
        let operation = RebaseOperationId::from_bytes([164; 16]);
        let sources = vec![self.ours];
        let plan = RebasePlan {
            project,
            operation,
            adapter_profile: profile,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "main".into(),
            original_tip: self.ours,
            boundary: self.base,
            onto: RefOnto::ObservedHead {
                branch: "alternate".into(),
                revision: self.theirs,
            },
            candidate: "candidate".into(),
            archive: "archive".into(),
            workspace: "rebase-workspace".into(),
            selected_range_commitment: rebase_data::range_commitment(
                project, operation, self.base, &sources,
            )
            .unwrap(),
            sources,
        };
        let p = self.write("plan.json", &serde_json::to_vec(&plan).unwrap());
        cid(&ok(&args(&[
            "rebase",
            "start",
            path(&self.repository),
            "--plan-json",
            path(&p),
            "--transaction",
            &tx(11).to_string(),
        ]))["receipt"]["revision"])
    }
    fn rebase(
        &self,
        op: &str,
        genesis: ContentId,
        checkpoint: ContentId,
        extra: &[&str],
    ) -> Vec<String> {
        let mut a = args(&[
            "bimopen",
            "rebase",
            op,
            path(&self.repository),
            "--adapter-profile",
            "2",
            "--genesis",
            &genesis.to_string(),
            "--checkpoint",
            &checkpoint.to_string(),
        ]);
        a.extend(extra.iter().map(|s| (*s).into()));
        a
    }
}
#[test]
fn edited_integration_redacts_inspection_reports_impact_and_exports_exact_dag_result() {
    let f = Fixture::new(false);
    let head = f.start();
    let conflict = f.conflict();
    let (key, raw) = f.edited_inputs(9);
    let resolve = f.resolve_args(head, conflict, &key, &raw);
    let chosen = ok(&resolve);
    let head = cid(&chosen["receipt"]["revision"]);
    let before = f.unchanged();
    let state = f.inspect();
    assert_eq!(state["integration_profile"], 4);
    assert_eq!(state["raw_payloads_included"], false);
    assert_eq!(
        state["inspection"]["resolutions"][0]["choice"]["edited"]["raw_bytes"],
        wall(9).len()
    );
    assert!(state["inspection"]["resolutions"][0]["choice"]["edited"]["raw"].is_null());
    let impact = ok(&f.integration("impact", &["--dependents-of", "7"]));
    assert_eq!(impact["read_only"], true);
    assert_eq!(impact["complete_reference_coverage"], false);
    assert_eq!(impact["semantically_validated"], false);
    assert_eq!(impact["impact"]["targets"][0]["candidate_count"], 2);
    assert_eq!(f.unchanged(), before);
    fail(
        &f.integration(
            "finalize",
            &[
                "--expected-head",
                &head.to_string(),
                "--transaction",
                &tx(30).to_string(),
            ],
        ),
        "unvalidated",
    );
    assert_eq!(f.unchanged(), before);
    let request = f.integration(
        "finalize",
        &[
            "--expected-head",
            &head.to_string(),
            "--transaction",
            &tx(30).to_string(),
            "--allow-unvalidated",
        ],
    );
    let result = ok(&request);
    let model = cid(&result["integration"]["target"]["revision"]);
    let historical = ok(&args(&[
        "workflow",
        "status",
        path(&f.repository),
        "--workspace-branch",
        "edited-workspace",
        "--checkpoint",
        &head.to_string(),
    ]));
    assert_eq!(
        ok(&args(&[
            "workflow",
            "status",
            path(&f.repository),
            "--checkpoint",
            &head.to_string()
        ])),
        historical
    );
    assert_eq!(historical["history_profile"], 4);
    assert_eq!(historical["state"]["phase"], "active");
    assert_eq!(historical["retained_choices"], 1);
    assert_eq!(historical["semantically_validated"], false);
    assert_eq!(
        historical["workflow_summary"],
        json!({
            "summary_version": 1,
            "format": "bimopen-integration",
            "schema_version": null,
            "adapter_profile": 4,
            "kind": "integration",
            "phase": "active",
            "checkpoint": head,
            "workspace_branch": "edited-workspace",
            "model_branch": "main"
        })
    );
    assert!(historical.get("resolutions").is_none());
    let repo = Repository::open(&f.repository).unwrap();
    assert_eq!(
        repo.bounded_revision_envelope(model).unwrap().parents(),
        &[f.ours, f.theirs]
    );
    let mut expected = snapshot(1);
    expected.records.remove(&RecordKey::Element(7));
    expected.records.insert(RecordKey::Type(7), wall(9));
    assert_eq!(
        load_snapshot(&repo, model, AdapterLimits::default()).unwrap(),
        expected
    );
    drop(repo);
    let output = f.directory.path().join("result.bimopen");
    ok(&args(&[
        "bimopen",
        "export",
        path(&f.repository),
        &model.to_string(),
        path(&output),
    ]));
    assert_eq!(
        native::read_exported_copy(&output, AdapterLimits::default()).unwrap(),
        expected
    );
    let before = f.unchanged();
    assert_eq!(
        ok(&resolve)["receipt"]["revision"],
        chosen["receipt"]["revision"]
    );
    assert_eq!(
        ok(&request)["integration"]["target"]["revision"],
        json!(model)
    );
    assert_eq!(f.unchanged(), before);
}
#[test]
fn edited_integration_file_inputs_and_legacy_surface_refuse_without_publication() {
    let f = Fixture::new(false);
    let head = f.start();
    let conflict = f.conflict();
    let (key, raw) = f.edited_inputs(9);
    let before = f.unchanged();
    let mut legacy = f.resolve_args(head, conflict, &key, &raw);
    legacy.retain(|s| s != "--edited");
    fail(
        &legacy,
        "edited record inputs require --edited and --choice edited",
    );
    assert_eq!(f.unchanged(), before);
    let bad = f.write("bad-key.json", br#"{"element":"7"} {}"#);
    fail(
        &f.resolve_args(head, conflict, &bad, &raw),
        "RecordKey JSON",
    );
    assert_eq!(f.unchanged(), before);
    let bad = f.write("bad.raw", &[0xc1]);
    fail(&f.resolve_args(head, conflict, &key, &bad), "");
    assert_eq!(f.unchanged(), before);
    let huge = f.directory.path().join("oversized.raw");
    fs::File::create(&huge)
        .unwrap()
        .set_len((16 << 20) + 1)
        .unwrap();
    fail(
        &f.resolve_args(head, conflict, &key, &huge),
        "rebase input bytes",
    );
    assert_eq!(f.unchanged(), before);
    #[cfg(unix)]
    {
        let link = f.directory.path().join("raw-link");
        std::os::unix::fs::symlink(&raw, &link).unwrap();
        fail(
            &f.resolve_args(head, conflict, &key, &link),
            "regular non-symlink",
        );
        assert_eq!(f.unchanged(), before);
    }
    let mut tiny = f.resolve_args(head, conflict, &key, &raw);
    tiny.extend(args(&["--max-edited-decision-bytes", "0"]));
    fail(&tiny, "");
    assert_eq!(f.unchanged(), before);
    assert_eq!(
        ok(&f.resolve_args(head, conflict, &key, &raw))["integration_profile"],
        4
    );
}
#[test]
fn edited_impact_quotas_and_dirty_saved_state_never_move_heads() {
    let f = Fixture::new(false);
    let head = f.start();
    let c = f.conflict();
    let (key, raw) = f.edited_inputs(9);
    ok(&f.resolve_args(head, c, &key, &raw));
    let before = f.unchanged();
    for extra in [
        vec!["--dependents-of", "7", "--max-reference-work", "0"],
        vec!["--dependents-of", "7", "--max-report-bytes", "0"],
    ] {
        fail(&f.integration("impact", &extra), "");
        assert_eq!(f.unchanged(), before);
    }
    let zero = ok(&f.integration("impact", &["--dependents-of", "7", "--limit", "0"]));
    assert_eq!(zero["impact"]["targets"][0]["candidate_count"], 2);
    assert_eq!(zero["impact"]["targets"][0]["candidate"], json!([]));
    assert_eq!(f.unchanged(), before);
    let dirty = Fixture::new(true);
    let before = dirty.unchanged();
    fail(
        &dirty.integration(
            "start",
            &[
                "--base",
                &dirty.base.to_string(),
                "--ours",
                &dirty.ours.to_string(),
                "--theirs",
                &dirty.theirs.to_string(),
                "--expected-target-head",
                &dirty.ours.to_string(),
                "--transaction",
                &tx(10).to_string(),
            ],
        ),
        "clean",
    );
    assert_eq!(dirty.unchanged(), before);
}
#[test]
fn adapter_two_owned_choices_are_redacted_and_apply_a_real_edited_change() {
    let f = Fixture::new(false);
    let g = f.rebase_start(2);
    let initial = ok(&f.rebase("inspect", g, g, &[]));
    let conflict = initial["conflicts"][0]["id"].clone();
    let file = f.write(
        "choices.json",
        &serde_json::to_vec(
            &json!([{"conflict":conflict,"choice":{"edited":{"key":{"view":"7"},"raw":wall(9)}}}]),
        )
        .unwrap(),
    );
    let decide = f.rebase(
        "decide",
        g,
        g,
        &[
            "--resolutions-json",
            path(&file),
            "--transaction",
            &tx(21).to_string(),
        ],
    );
    let decision = ok(&decide);
    let checkpoint = cid(&decision["checkpoint"]);
    let state = ok(&f.rebase("inspect", g, checkpoint, &[]));
    assert_eq!(state["adapter_profile"], 2);
    assert_eq!(state["raw_payloads_included"], false);
    assert_eq!(
        state["resolutions"][0]["choice"]["edited"]["raw_bytes"],
        wall(9).len()
    );
    assert!(state["resolutions"][0]["choice"]["edited"]["raw"].is_null());
    let before = f.unchanged();
    let impact = ok(&f.rebase("impact", g, checkpoint, &["--dependents-of", "7"]));
    assert_eq!(impact["read_only"], true);
    assert_eq!(impact["impact"]["targets"][0]["candidate_count"], 2);
    assert_eq!(f.unchanged(), before);
    let apply = f.rebase(
        "apply",
        g,
        checkpoint,
        &[
            "--model-transaction",
            &tx(31).to_string(),
            "--completion-transaction",
            &tx(32).to_string(),
            "--allow-unvalidated",
        ],
    );
    let result = ok(&apply);
    assert_eq!(result["replay"]["disposition"], "applied");
    assert_eq!(result["replay"]["semantically_validated"], false);
    let model = cid(&result["replay"]["model"]["revision"]);
    let repo = Repository::open(&f.repository).unwrap();
    let mut expected = snapshot(2);
    expected.records.remove(&RecordKey::Element(7));
    expected.records.insert(RecordKey::View(7), wall(9));
    assert_eq!(
        load_snapshot(&repo, model, AdapterLimits::default()).unwrap(),
        expected
    );
    drop(repo);
    let before = f.unchanged();
    let historical = ok(&args(&[
        "workflow",
        "status",
        path(&f.repository),
        "--genesis",
        &g.to_string(),
        "--checkpoint",
        &checkpoint.to_string(),
    ]));
    assert_eq!(historical["history_format"], "bimopen-replay");
    assert_eq!(historical["history_profile"], 2);
    assert_eq!(
        ok(&args(&[
            "workflow",
            "status",
            path(&f.repository),
            "--checkpoint",
            &checkpoint.to_string()
        ])),
        historical
    );
    assert_eq!(
        historical["workflow_summary"],
        json!({
            "summary_version": 1,
            "format": "bimopen-replay",
            "schema_version": null,
            "adapter_profile": 2,
            "kind": "linear-replay",
            "phase": "active",
            "checkpoint": checkpoint,
            "workspace_branch": "rebase-workspace",
            "model_branch": "candidate"
        })
    );
    assert_eq!(
        historical["current_decision"]["introduction_predecessor"],
        json!(g)
    );
    assert_eq!(historical["retained_choices"], 1);
    assert!(historical["current_decision"].get("payload").is_none());
    assert_eq!(ok(&decide)["checkpoint"], decision["checkpoint"]);
    assert_eq!(ok(&apply)["replay"]["model"]["revision"], json!(model));
    assert_eq!(f.unchanged(), before);
}
#[test]
fn adapter_two_edit_equal_to_mapped_value_is_a_genuine_skip() {
    let f = Fixture::new(false);
    let g = f.rebase_start(2);
    let initial = ok(&f.rebase("inspect", g, g, &[]));
    let file=f.write("same.json",&serde_json::to_vec(&json!([{"conflict":initial["conflicts"][0]["id"],"choice":{"edited":{"key":{"element":"7"},"raw":wall(2)}}}])).unwrap());
    let d = ok(&f.rebase(
        "decide",
        g,
        g,
        &[
            "--resolutions-json",
            path(&file),
            "--transaction",
            &tx(22).to_string(),
        ],
    ));
    let checkpoint = cid(&d["checkpoint"]);
    let result = ok(&f.rebase(
        "apply",
        g,
        checkpoint,
        &[
            "--model-transaction",
            &tx(33).to_string(),
            "--completion-transaction",
            &tx(34).to_string(),
            "--allow-unvalidated",
        ],
    ));
    assert_eq!(result["replay"]["disposition"], "skipped");
    assert!(result["replay"]["model"].is_null());
    let repo = Repository::open(&f.repository).unwrap();
    assert_eq!(repo.head("candidate").unwrap(), Some(f.theirs));
    assert_eq!(repo.head("main").unwrap(), Some(f.ours));
}
#[test]
fn adapter_mismatch_and_malformed_oversized_owned_json_refuse_without_writes() {
    let f = Fixture::new(false);
    let g = f.rebase_start(2);
    let before = f.unchanged();
    let mut legacy = f.rebase("inspect", g, g, &[]);
    let position = legacy
        .iter()
        .position(|s| s == "--adapter-profile")
        .unwrap();
    legacy[position + 1] = "1".into();
    fail(&legacy, "unsupported native rebase profile");
    assert_eq!(f.unchanged(), before);
    let initial = ok(&f.rebase("inspect", g, g, &[]));
    let c = initial["conflicts"][0]["id"].clone();
    for (name, value) in [
        (
            "unknown.json",
            json!([{"conflict":c,"choice":"ours","unknown":1}]),
        ),
        (
            "wrong-key.json",
            json!([{"conflict":c,"choice":{"edited":{"key":{"element":"8"},"raw":wall(9)}}}]),
        ),
    ] {
        let file = f.write(name, &serde_json::to_vec(&value).unwrap());
        fail(
            &f.rebase(
                "decide",
                g,
                g,
                &[
                    "--resolutions-json",
                    path(&file),
                    "--transaction",
                    &tx(25).to_string(),
                ],
            ),
            "",
        );
        assert_eq!(f.unchanged(), before);
    }
    let file = f.write("trailing.json", b"[] {}");
    fail(
        &f.rebase(
            "decide",
            g,
            g,
            &[
                "--resolutions-json",
                path(&file),
                "--transaction",
                &tx(25).to_string(),
            ],
        ),
        "invalid edited native resolution JSON",
    );
    assert_eq!(f.unchanged(), before);
    let huge = f.directory.path().join("huge.json");
    fs::File::create(&huge)
        .unwrap()
        .set_len((4 << 20) + 1)
        .unwrap();
    fail(
        &f.rebase(
            "decide",
            g,
            g,
            &[
                "--resolutions-json",
                path(&huge),
                "--transaction",
                &tx(25).to_string(),
            ],
        ),
        "rebase input bytes",
    );
    assert_eq!(f.unchanged(), before);
    let other = Fixture::new(false);
    let old = other.rebase_start(1);
    let before = other.unchanged();
    fail(
        &other.rebase("inspect", old, old, &[]),
        "unsupported native rebase profile",
    );
    assert_eq!(other.unchanged(), before);
}
