// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, MaintenanceLimits, ProjectId, Repository, TransactionId,
    adapter::{
        AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationContext, OperationLimits,
        opaque::OpaqueAdapter,
    },
    project_directory::{
        DirectoryEncodingLimits, DirectoryEntry, DirectoryTarget, InventoryPackEndpoints,
        InventoryPackLimits, ProjectArtifact, ProjectDirectory, write_experimental_inventory_pack,
    },
    revision::{ProjectInventoryRevision, StoredRevisionEnvelope},
};
use serde_json::Value;
use std::{path::Path, process::Command, time::Duration};

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn run(args: &[&str], success: bool) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.success(),
        success,
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if success {
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
    } else {
        Value::Null
    }
}

struct FixedClock;
impl Clock for FixedClock {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

#[test]
fn explicit_transition_backs_up_and_restores_one_shared_history() {
    let directory = tempfile::tempdir().unwrap();
    let repository_path = directory.path().join("repo");
    let project = ProjectId::from_bytes([31; 16]);
    drop(Repository::create(&repository_path, project).unwrap());
    let original = directory.path().join("original.bin");
    let payload = b"\x00inventory artifact\n\xff";
    std::fs::write(&original, payload).unwrap();
    let saved = run(
        &[
            "opaque",
            "save",
            path(&repository_path),
            path(&original),
            "--transaction",
            &TransactionId::from_bytes([32; 16]).to_string(),
        ],
        true,
    );
    let base: ContentId = saved["receipt"]["revision"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let repo = Repository::open(&repository_path).unwrap();
    let declaration = AdapterDeclaration {
        project,
        lineage: Vec::new(),
        descriptor: OpaqueAdapter::default().descriptor().clone(),
    };
    let mut context =
        OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled).unwrap();
    repo.upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    repo.upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let artifact = ProjectArtifact {
        identity: ContentId::hash(b"model artifact"),
        declaration,
        record_root: repo.revision(base).unwrap().root,
    }
    .encode_native_object(&mut context)
    .unwrap();
    let artifact_id = ContentId::hash(&artifact);
    let entries = vec![
        DirectoryEntry::new(
            "model".into(),
            "model".into(),
            DirectoryTarget::Artifact(artifact_id),
        )
        .unwrap(),
    ];
    drop(repo);

    let inventory = ProjectDirectory::new(entries, 4, 64)
        .unwrap()
        .encode_native_object(DirectoryEncodingLimits {
            max_entries: 4,
            max_name_bytes: 64,
            max_encoded_bytes: 512,
        })
        .unwrap();
    let root = ContentId::hash(&inventory);
    let revision = StoredRevisionEnvelope::Inventory(ProjectInventoryRevision {
        project,
        transaction: TransactionId::from_bytes([34; 16]),
        parents: vec![base],
        directory_root: root,
        request: ContentId::hash(b"inventory CLI transition"),
        message: "First project inventory".into(),
    })
    .encode()
    .unwrap();
    let head = ContentId::hash(&revision);
    let endpoints = InventoryPackEndpoints { base, head };
    let mut frames = [
        (root, inventory.as_slice()),
        (head, revision.as_slice()),
        (artifact_id, artifact.as_slice()),
    ];
    frames.sort_unstable_by_key(|frame| frame.0);
    let pack_path = directory.path().join("transition.pack");
    let file = std::fs::File::create(&pack_path).unwrap();
    write_experimental_inventory_pack(
        file,
        endpoints,
        &frames,
        InventoryPackLimits {
            max_objects: 3,
            max_object_bytes: 1024,
            max_total_bytes: 2048,
        },
    )
    .unwrap();

    let base_text = base.to_string();
    let head_text = head.to_string();
    let mut args = vec![
        "inventory-pack",
        "transition",
        path(&repository_path),
        path(&pack_path),
        "main",
        "--base",
        &base_text,
        "--head",
        &head_text,
    ];
    run(&args, false);
    assert_eq!(
        Repository::open(&repository_path)
            .unwrap()
            .head("main")
            .unwrap(),
        Some(base)
    );
    args.push("--confirm-transition");
    run(&args, true);
    assert!(Repository::open(&repository_path).is_err());

    let inspection = run(&["inventory", "inspect", path(&repository_path)], true);
    assert_eq!(inspection["head"], head_text);
    assert_eq!(inspection["parents"], serde_json::json!([base_text]));
    assert_eq!(inspection["content"]["root"], root.to_string());

    let page = run(&["inventory", "list", path(&repository_path)], true);
    assert_eq!(page["revision"], head_text);
    assert_eq!(
        page["entries"],
        serde_json::json!([
            {"name": "model", "key": "model", "kind": "artifact", "id": artifact_id}
        ])
    );
    assert!(page["next_after"].is_null());
    let saved_artifact = run(
        &[
            "inventory",
            "artifact",
            path(&repository_path),
            "--path",
            "model",
            "--revision",
            &head_text,
        ],
        true,
    );
    assert_eq!(saved_artifact["artifact"], artifact_id.to_string());
    assert_eq!(
        saved_artifact["declaration"]["project"],
        project.to_string()
    );

    let destination = directory.path().join("checked-out.bin");
    let checkout_args = [
        "inventory",
        "checkout",
        path(&repository_path),
        path(&destination),
        "--path",
        "model",
        "--revision",
        &head_text,
    ];
    let checkout = run(&checkout_args, true);
    assert_eq!(checkout["artifact"], artifact_id.to_string());
    assert_eq!(checkout["file_bytes"], payload.len());
    assert_eq!(std::fs::read(&destination).unwrap(), payload);
    std::fs::write(&destination, b"existing bytes").unwrap();
    run(&checkout_args, false);
    assert_eq!(std::fs::read(&destination).unwrap(), b"existing bytes");

    let renamed = ProjectDirectory::new(
        vec![
            DirectoryEntry::new(
                "renamed-model".into(),
                "renamed-model".into(),
                DirectoryTarget::Artifact(artifact_id),
            )
            .unwrap(),
        ],
        4,
        64,
    )
    .unwrap()
    .encode_native_object(DirectoryEncodingLimits {
        max_entries: 4,
        max_name_bytes: 64,
        max_encoded_bytes: 512,
    })
    .unwrap();
    let renamed_root = ContentId::hash(&renamed);
    let next_revision = StoredRevisionEnvelope::Inventory(ProjectInventoryRevision {
        project,
        transaction: TransactionId::from_bytes([35; 16]),
        parents: vec![head],
        directory_root: renamed_root,
        request: ContentId::hash(b"rename the model"),
        message: "Rename the model".into(),
    })
    .encode()
    .unwrap();
    let next_head = ContentId::hash(&next_revision);
    let next_head_text = next_head.to_string();
    let next_pack = directory.path().join("advance.pack");
    let mut frames = [
        (renamed_root, renamed.as_slice()),
        (next_head, next_revision.as_slice()),
    ];
    frames.sort_unstable_by_key(|frame| frame.0);
    write_experimental_inventory_pack(
        std::fs::File::create(&next_pack).unwrap(),
        InventoryPackEndpoints {
            base: head,
            head: next_head,
        },
        &frames,
        InventoryPackLimits {
            max_objects: 2,
            max_object_bytes: 1024,
            max_total_bytes: 2048,
        },
    )
    .unwrap();
    let apply = [
        "inventory-pack",
        "apply",
        path(&repository_path),
        path(&next_pack),
        "main",
        "--base",
        &head_text,
        "--head",
        &next_head_text,
    ];
    let applied = run(&apply, true);
    assert_eq!(applied["receipt"]["stats"]["objects_inserted"], 2);
    assert_eq!(applied["receipt"]["replayed"], false);
    assert_eq!(run(&apply, true)["receipt"]["replayed"], true);
    run(
        &[
            "inventory-pack",
            "apply",
            path(&repository_path),
            path(&pack_path),
            "main",
            "--base",
            &base_text,
            "--head",
            &head_text,
        ],
        false,
    );
    let inspection = run(&["inventory", "inspect", path(&repository_path)], true);
    assert_eq!(inspection["head"], next_head_text);
    assert_eq!(inspection["parents"], serde_json::json!([head_text]));
    let historical = run(
        &[
            "inventory",
            "artifact",
            path(&repository_path),
            "--path",
            "model",
            "--revision",
            &head_text,
        ],
        true,
    );
    assert_eq!(historical["artifact"], artifact_id.to_string());

    let archive = directory.path().join("inventory.backup");
    let backup = run(
        &[
            "inventory",
            "backup",
            path(&repository_path),
            path(&archive),
        ],
        true,
    );
    let snapshot = backup["inventory_backup"]["snapshot"].as_str().unwrap();
    let restored_path = directory.path().join("restored");
    run(
        &[
            "inventory",
            "restore",
            path(&archive),
            path(&restored_path),
            "--project",
            &project.to_string(),
            "--snapshot",
            snapshot,
        ],
        true,
    );
    assert_eq!(
        run(&["inventory", "inspect", path(&restored_path)], true),
        inspection
    );
}
