// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, ProjectId, Repository, TransactionId,
    adapter::{
        AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationContext, OperationLimits,
        codec,
        opaque::OpaqueAdapter,
        scene::{
            Bounds3, GeometryCoverage, IdentityCoverage, SCENE_PROTOCOL_VERSION, SceneDescriptor,
            SceneLimits, SceneProvider, SceneSink, wire::write_scene,
        },
    },
};
use gitb_editor_client::{EditTarget, EditorClient, Error as ClientError};
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

struct TestClock(Instant);
impl Clock for TestClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

struct EmptyScene(SceneDescriptor);
impl SceneProvider for EmptyScene {
    fn describe_scene(
        &self,
        _: ProjectId,
        _: ContentId,
        _: &mut OperationContext<'_>,
    ) -> gitb_core::Result<SceneDescriptor> {
        Ok(self.0.clone())
    }

    fn stream_scene(
        &self,
        _: &SceneDescriptor,
        _: &mut dyn SceneSink,
        _: &mut OperationContext<'_>,
    ) -> gitb_core::Result<()> {
        Ok(())
    }
}

fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(args)
        .output()
        .unwrap()
}

fn run(args: &[&str]) -> Value {
    let output = call(args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
}

#[test]
fn export_and_attach_scene_to_the_exact_revision_on_another_replica() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    let replica = directory.path().join("replica");
    let input = directory.path().join("scene.gbsc");
    let exported = directory.path().join("portable.gbsc");
    let backup = directory.path().join("history");
    let project = ProjectId::from_bytes([1; 16]);
    let repo = Repository::create(&source, project).unwrap();
    let clock = TestClock(Instant::now());
    let mut cx =
        OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled).unwrap();
    let declaration = codec::encode_declaration(
        &AdapterDeclaration {
            project,
            lineage: Vec::new(),
            descriptor: OpaqueAdapter::default().descriptor().clone(),
        },
        &mut cx,
    )
    .unwrap();
    let adapter_declaration = ContentId::hash(&declaration);
    let revision = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([2; 16]),
            expected_head: None,
            message: "Initial revision".into(),
            changes: vec![Change {
                element: codec::manifest_id(),
                expected: None,
                value: Some(declaration),
            }],
        })
        .unwrap()
        .revision;
    let other = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([3; 16]),
            expected_head: Some(revision),
            message: "Later revision".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([4; 16]),
                expected: None,
                value: Some(vec![1]),
            }],
        })
        .unwrap()
        .revision;
    drop(repo);

    let scene = EmptyScene(SceneDescriptor {
        protocol_version: SCENE_PROTOCOL_VERSION,
        project,
        revision,
        adapter_declaration,
        scene_id: ContentId::hash(b"scene"),
        generator_id: "fixture".into(),
        generator_version: "1".into(),
        coordinate_system: "right-handed-y-up".into(),
        units: "m".into(),
        geometry_scope: "model".into(),
        bounds: Bounds3 {
            min: [0.; 3],
            max: [0.; 3],
        },
        object_count: 0,
        identity_coverage: IdentityCoverage::Permanent,
        geometry_coverage: GeometryCoverage::Complete,
    });
    let mut bytes = Vec::new();
    write_scene(
        &scene,
        project,
        revision,
        &mut bytes,
        SceneLimits::default(),
        &mut cx,
    )
    .unwrap();
    fs::write(&input, &bytes).unwrap();

    let rev = revision.to_string();
    let source_path = source.to_str().unwrap();
    let replica_path = replica.to_str().unwrap();
    let input = input.to_str().unwrap();
    let export = exported.to_str().unwrap();
    let backup = backup.to_str().unwrap();
    let available = json!({"revision": revision, "available": true, "scene_bytes": bytes.len()});
    let missing = json!({"revision": revision, "available": false, "scene_bytes": null});
    assert_eq!(run(&["scene", "status", source_path, &rev]), missing);
    assert!(
        !call(&["scene", "attach", source_path, &other.to_string(), input])
            .status
            .success()
    );
    assert!(!source.join("scenes").exists());
    for _ in 0..2 {
        assert_eq!(
            run(&["scene", "attach", source_path, &rev, input]),
            available
        );
    }
    assert_eq!(
        run(&["scene", "export", source_path, &rev, export]),
        available
    );
    assert!(
        !call(&["scene", "export", source_path, &rev, export])
            .status
            .success()
    );
    assert_eq!(fs::read(&exported).unwrap(), bytes);

    let report = run(&["backup", source_path, backup]);
    run(&[
        "restore",
        backup,
        replica_path,
        "--expected-snapshot",
        report["snapshot"].as_str().unwrap(),
    ]);
    assert_eq!(run(&["scene", "status", replica_path, &rev]), missing);
    let inbox = tempfile::tempdir_in(directory.path()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(inbox.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let target = EditTarget {
        project,
        replica: Repository::open(&replica)
            .unwrap()
            .physical_replica_id()
            .unwrap(),
        branch: "main".into(),
    };
    let launch = |with_inbox: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_gitb"));
        command
            .args([
                "serve-stdio",
                replica_path,
                "--project",
                &project.to_string(),
            ])
            .args(["--edit-branch", &target.branch])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if with_inbox {
            command.arg("--scene-inbox").arg(inbox.path());
        }
        let mut child = command.spawn().unwrap();
        let client = EditorClient::connect(
            child.stdout.take().unwrap(),
            child.stdin.take().unwrap(),
            target.clone(),
        )
        .unwrap();
        (child, client)
    };
    let (mut child, mut client) = launch(false);
    assert_eq!(client.scene_file_limit(), None);
    assert!(matches!(
        client.scene_status(revision),
        Err(ClientError::Input(_))
    ));
    assert_eq!(client.head().unwrap(), Some(other));
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());

    let (mut child, mut client) = launch(true);
    assert_eq!(client.scene_file_limit(), Some(32 << 20));
    assert_eq!(client.preview_scene_file_limit(), Some(2 << 20));
    assert!(!client.preview_scene_status(revision).unwrap().available);
    assert!(!client.scene_status(revision).unwrap().available);
    let digest = ContentId::hash(&bytes);
    let staged = inbox.path().join(format!("{digest}.gbsc"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&exported, &staged).unwrap();
        assert!(matches!(
            client.attach_scene(revision, digest),
            Err(ClientError::Remote {
                terminal: false,
                ..
            })
        ));
        fs::remove_file(&staged).unwrap();
    }
    fs::write(&staged, b"wrong bytes").unwrap();
    assert!(matches!(
        client.attach_scene(revision, digest),
        Err(ClientError::Remote {
            terminal: false,
            ..
        })
    ));
    assert!(!client.scene_status(revision).unwrap().available);

    fs::write(&staged, &bytes).unwrap();
    assert!(matches!(
        client.attach_scene(other, digest),
        Err(ClientError::Remote {
            terminal: false,
            ..
        })
    ));
    assert!(
        client
            .attach_preview_scene(revision, digest)
            .unwrap()
            .available
    );
    assert!(!client.scene_status(revision).unwrap().available);
    let attached = client.attach_scene(revision, digest).unwrap();
    assert_eq!(attached.scene_bytes, Some(bytes.len()));
    assert_eq!(client.attach_scene(revision, digest).unwrap(), attached);
    assert_eq!(client.scene_status(revision).unwrap(), attached);
    assert!(!client.scene_status(other).unwrap().available);
    assert_eq!(client.head().unwrap(), Some(other));
    assert_eq!(fs::read(&staged).unwrap(), bytes);
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());

    assert_eq!(
        run(&["scene", "attach", replica_path, &rev, export]),
        available
    );
    assert_eq!(run(&["scene", "status", replica_path, &rev]), available);
    let preview_export = directory.path().join("exported-preview.gbsc");
    assert_eq!(
        run(&[
            "scene",
            "export",
            replica_path,
            &rev,
            preview_export.to_str().unwrap(),
            "--level",
            "preview"
        ]),
        available
    );
    assert_eq!(fs::read(preview_export).unwrap(), bytes);

    let selection = directory.path().join("scene-set");
    let selection_text = selection.to_str().unwrap();
    let pack_args = [
        "scene",
        "pack",
        replica_path,
        selection_text,
        "--revision",
        &rev,
        "--revision",
        &other.to_string(),
    ];
    let selected = run(&pack_args);
    assert_eq!(selected["revisions"], json!([revision]));
    assert_eq!(selected["missing_revisions"], json!([other]));
    assert_eq!(selected["scenes"]["count"], 2);
    assert!(!call(&pack_args).status.success());
    let index = selected["scene_index"].as_str().unwrap();
    let transfer_target = directory.path().join("after-model-sync");
    let transfer_path = transfer_target.to_str().unwrap();
    run(&[
        "restore",
        backup,
        transfer_path,
        "--expected-snapshot",
        report["snapshot"].as_str().unwrap(),
    ]);
    let unpack = [
        "scene",
        "unpack",
        transfer_path,
        selection_text,
        "--expected-index",
        index,
    ];
    let limited = [unpack.as_slice(), &["--max-bytes", "1"]].concat();
    assert!(!call(&limited).status.success());
    assert!(!transfer_target.join("scenes").exists());

    let mut conflicting = EmptyScene(scene.0.clone());
    conflicting.0.scene_id = ContentId::hash(b"different scene");
    let mut conflict = Vec::new();
    write_scene(
        &conflicting,
        project,
        revision,
        &mut conflict,
        SceneLimits::default(),
        &mut cx,
    )
    .unwrap();
    let conflicting_file = directory.path().join("conflict.gbsc");
    fs::write(&conflicting_file, conflict).unwrap();
    run(&[
        "scene",
        "attach",
        transfer_path,
        &rev,
        conflicting_file.to_str().unwrap(),
        "--level",
        "preview",
    ]);
    assert!(!call(&unpack).status.success());
    assert_eq!(run(&["scene", "status", transfer_path, &rev]), missing);
    fs::remove_file(
        transfer_target
            .join("scenes")
            .join(format!("{rev}.preview.gbsc")),
    )
    .unwrap();

    let installed = run(&unpack);
    assert_eq!(installed["installed"], 2);
    assert_eq!(installed["already_present"], 0);
    let replayed = run(&unpack);
    assert_eq!(replayed["installed"], 0);
    assert_eq!(replayed["already_present"], 2);
    assert_eq!(
        run(&["head", transfer_path, "--branch", "main"])["head"],
        json!(other)
    );
    assert_eq!(run(&["scene", "status", transfer_path, &rev]), available);
    assert_eq!(
        run(&["scene", "status", transfer_path, &rev, "--level", "preview"]),
        available
    );

    let package = directory.path().join("portable-project");
    let package_text = package.to_str().unwrap();
    let packed = run(&["backup", replica_path, package_text, "--include-scenes"]);
    assert_eq!(packed["snapshot"], report["snapshot"]);
    assert_eq!(packed["scenes"]["count"], 2);
    assert_eq!(packed["scenes"]["bytes"], (bytes.len() + 32) * 2);
    let index = packed["scene_index"].as_str().unwrap();
    let path = directory.path().join("full-restore");
    let restored = path.to_str().unwrap();
    let snapshot = packed["snapshot"].as_str().unwrap();
    let result = run(&[
        "restore",
        package_text,
        restored,
        "--expected-snapshot",
        snapshot,
        "--expected-scene-index",
        index,
    ]);
    assert_eq!(result, packed);
    assert_eq!(
        run(&["head", restored, "--branch", "main"])["head"],
        json!(other)
    );
    assert_eq!(run(&["scene", "status", restored, &rev]), available);
    assert_eq!(
        run(&["scene", "status", restored, &rev, "--level", "preview"]),
        available
    );
    let exact = directory.path().join("restored-detail.gbsc");
    assert_eq!(
        run(&["scene", "export", restored, &rev, exact.to_str().unwrap()]),
        available
    );
    assert_eq!(fs::read(exact).unwrap(), bytes);
    assert!(
        !call(&["backup", replica_path, package_text, "--include-scenes"])
            .status
            .success()
    );

    let rejected_path = directory.path().join("incomplete-restore");
    let rejected_text = rejected_path.to_str().unwrap();
    assert!(
        !call(&[
            "restore",
            package_text,
            rejected_text,
            "--expected-scene-index",
            &ContentId::hash(b"incorrect index").to_string(),
        ])
        .status
        .success()
    );
    assert!(!rejected_path.exists());
    fs::remove_file(package.join("scenes").join(format!("{rev}.preview.gbsc"))).unwrap();
    assert!(
        !call(&["restore", package_text, rejected_text])
            .status
            .success()
    );
    assert!(!rejected_path.exists());

    fs::write(
        replica.join("scenes").join(format!("{rev}.gbsc")),
        b"corrupt",
    )
    .unwrap();
    assert!(
        !call(&["scene", "status", replica_path, &rev])
            .status
            .success()
    );
    let rejected = directory.path().join("rejected.gbsc");
    assert!(
        !call(&[
            "scene",
            "export",
            replica_path,
            &rev,
            rejected.to_str().unwrap()
        ])
        .status
        .success()
    );
    assert!(!rejected.exists());
    let (mut child, mut client) = launch(true);
    assert!(matches!(
        client.scene_status(revision),
        Err(ClientError::Remote {
            terminal: false,
            ..
        })
    ));
    assert_eq!(client.head().unwrap(), Some(other));
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
}
