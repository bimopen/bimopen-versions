// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, ProjectId, Repository, TransactionId,
    adapter::{
        AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationContext, OperationLimits,
        codec,
        opaque::OpaqueAdapter,
        scene::{SceneLimits, wire::write_scene},
    },
};
#[path = "support/empty_scene.rs"]
mod scene_fixture;
use bimv_editor_client::{EditTarget, EditorClient, Error as ClientError};
use bimv_exchange::transfer::{Limits, stream::Download};
use scene_fixture::{EmptyScene, empty_scene};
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

fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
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
fn attaches_manual_capture_to_a_retained_bimopen_revision() {
    use bimv_bimopen::native::archive2027::ArchiveAdapter;
    use bimv_core::adapter::scene::{GeometryCoverage, IdentityCoverage, wire::verify_scene};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("repo");
    let project = ProjectId::from_bytes([6; 16]);
    let repo = Repository::create(&path, project).unwrap();
    let clock = TestClock(Instant::now());
    let mut cx =
        OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled).unwrap();
    let commit = |branch: &str, transaction, descriptor, cx: &mut OperationContext<'_>| {
        let declaration = codec::encode_declaration(
            &AdapterDeclaration {
                project,
                lineage: Vec::new(),
                descriptor,
            },
            cx,
        )
        .unwrap();
        repo.commit(&CommitRequest {
            branch: branch.into(),
            transaction,
            expected_head: None,
            message: "Initial revision".into(),
            changes: vec![Change {
                element: codec::manifest_id(),
                expected: None,
                value: Some(declaration),
            }],
        })
        .unwrap()
        .revision
    };
    let revision = commit(
        "main",
        TransactionId::from_bytes([7; 16]),
        ArchiveAdapter::default().descriptor().clone(),
        &mut cx,
    )
    .to_string();
    repo.create_branch("opaque", None).unwrap();
    let opaque = commit(
        "opaque",
        TransactionId::from_bytes([8; 16]),
        OpaqueAdapter::default().descriptor().clone(),
        &mut cx,
    )
    .to_string();
    drop(repo);

    let input = directory.path().join("model.bimvquery");
    let elements = br#"[
        {"id":7,"uid":"01010101010101010101010101010101","category":"Walls","name":"Wall"},
        {"id":8,"uid":"02020202020202020202020202020202","category":"Walls","name":"Far wall"}
    ]"#;
    let parts = br#"[
        {"id":7,"category":"Walls","material":"Brick","color":[1,0,0,1],"tris":[0,0,0,1,0,0,0,1,0]},
        {"id":8,"category":"Walls","material":"Brick","color":[1,0,0,1],"tris":[3,0,0,4,0,0,3,1,0]}
    ]"#;
    let mut bytes = b"BIMVQ\0\x01\0".to_vec();
    bytes.extend_from_slice(&(elements.len() as u64).to_be_bytes());
    bytes.extend_from_slice(&(parts.len() as u64).to_be_bytes());
    bytes.extend_from_slice(elements);
    bytes.extend_from_slice(parts);
    fs::write(&input, &bytes).unwrap();
    let attach = |revision, scope| {
        [
            "scene",
            "attach-bimopen-capture",
            path.to_str().unwrap(),
            revision,
            input.to_str().unwrap(),
            "--view-scope",
            scope,
        ]
    };
    let automatic = || {
        [
            "scene",
            "attach-bimopen-capture",
            path.to_str().unwrap(),
            &revision,
            input.to_str().unwrap(),
        ]
    };
    assert!(!call(&automatic()).status.success());
    assert!(!call(&attach(&opaque, "Coordination 3D")).status.success());
    bytes[6] = 2;
    let scope = b"Coordination 3D";
    bytes.splice(
        24..24,
        (scope.len() as u16)
            .to_be_bytes()
            .into_iter()
            .chain(scope.iter().copied()),
    );
    fs::write(&input, &bytes).unwrap();
    assert!(!call(&attach(&revision, "Another view")).status.success());
    assert!(!path.join("scenes").exists());
    let first = run(&automatic());
    assert_eq!(first, run(&attach(&revision, "Coordination 3D")));
    let spatial = |max_meshes| {
        [
            attach(&revision, "Coordination 3D").as_slice(),
            &["--spatial", "--max-meshes-per-block", max_meshes],
        ]
        .concat()
    };
    let tiles = run(&spatial("1"));
    assert_eq!(tiles["tile_count"], 2);
    assert_eq!(tiles["revision"], revision);
    assert_eq!(tiles, run(&spatial("1")));
    assert!(!call(&spatial("2")).status.success());
    assert_eq!(tiles, run(&spatial("1")));
    assert!(
        !fs::read_dir(&path)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(".capture-tiles-"))
    );
    assert_eq!(fs::read(input).unwrap(), bytes);

    let exported = directory.path().join("capture.gbsc");
    run(&[
        "scene",
        "export",
        path.to_str().unwrap(),
        &revision,
        exported.to_str().unwrap(),
    ]);
    let scene = fs::read(exported).unwrap();
    let (descriptor, _) = verify_scene(&scene, SceneLimits::default(), &mut cx).unwrap();
    assert_eq!(descriptor.revision.to_string(), revision);
    assert_eq!(descriptor.scene_id, ContentId::hash(&bytes));
    assert_eq!(descriptor.project, project);
    assert_eq!(descriptor.geometry_scope, "Coordination 3D");
    assert_eq!(descriptor.coordinate_system, "right-handed-y-up");
    assert_eq!(descriptor.object_count, 2);
    assert_eq!(descriptor.geometry_coverage, GeometryCoverage::Partial);
    assert_eq!(
        descriptor.identity_coverage,
        IdentityCoverage::RepresentationOnly
    );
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

    let scene = empty_scene(project, revision, adapter_declaration);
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
    let outbox = tempfile::tempdir_in(directory.path()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(outbox.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let launch = |with_inbox: bool, attachment: Option<(usize, u64)>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bimv"));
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
            command
                .arg("--scene-inbox")
                .arg(inbox.path())
                .arg("--scene-outbox")
                .arg(outbox.path());
        }
        if let Some((bytes, seconds)) = attachment {
            command.args([
                "--scene-attachment-bytes",
                &bytes.to_string(),
                "--scene-attachment-seconds",
                &seconds.to_string(),
            ]);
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
    let (mut child, mut client) = launch(false, None);
    assert_eq!(client.scene_file_limit(), None);
    assert!(!client.scene_publication());
    assert!(matches!(
        client.publish_scene_transfer(revision),
        Err(ClientError::Input(_))
    ));
    assert!(matches!(
        client.scene_status(revision),
        Err(ClientError::Input(_))
    ));
    assert_eq!(client.head().unwrap(), Some(other));
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());

    let (mut child, mut client) = launch(true, None);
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
    assert!(client.scene_publication());
    assert!(client.publish_scene_transfer(other).is_err());
    let publication = client.publish_scene_transfer(revision).unwrap();
    assert_eq!(publication.project, project);
    assert_eq!(publication.revision, revision);
    let publication_dir = outbox.path().join(revision.to_string());
    assert!(publication_dir.join("scene-set.bin").is_file());
    assert!(publication_dir.join("manifest.bin").is_file());
    assert!(client.publish_scene_transfer(revision).is_err());
    assert_eq!(client.head().unwrap(), Some(other));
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
    let prepared = directory.path().join("prepared-scenes");
    let prepare = [
        "exchange",
        "transfer",
        "prepare-scenes",
        selection_text,
        prepared.to_str().unwrap(),
        "--expected-index",
        index,
    ];
    let wrong = ContentId::hash(b"incorrect index").to_string();
    let mut wrong_prepare = prepare;
    wrong_prepare[6] = &wrong;
    assert!(!call(&wrong_prepare).status.success());
    assert!(!prepared.exists());
    let transport = run(&prepare);
    assert_eq!(transport["scene_index"], index);
    assert_eq!(
        transport["transfer_id"],
        publication.transfer_id.to_string()
    );
    assert_eq!(transport["project"], project.to_string());
    assert!(!call(&prepare).status.success());

    let carrier = prepared.join("scene-set.bin");
    let manifest = prepared.join("manifest.bin");
    let transfer_id = transport["transfer_id"].as_str().unwrap();
    let cache = tempfile::tempdir_in(directory.path()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(cache.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let download = |chunks| {
        let mut server = Command::new(env!("CARGO_BIN_EXE_bimv"))
            .args(["exchange", "transfer", "serve"])
            .arg(&carrier)
            .arg(&manifest)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let report = Download::connect(
            server.stdout.take().unwrap(),
            server.stdin.take().unwrap(),
            transfer_id.parse().unwrap(),
            Limits::default(),
        )
        .unwrap()
        .receive(cache.path(), chunks)
        .unwrap();
        assert!(server.wait().unwrap().success());
        report
    };
    let unpack_transport = [
        "exchange",
        "transfer",
        "unpack-scenes",
        cache.path().to_str().unwrap(),
        inbox.path().to_str().unwrap(),
        "--expected-manifest",
        transfer_id,
        "--expected-index",
        index,
    ];
    let staged_package = inbox.path().join(index);
    assert!(!download(0).transport_complete);
    assert!(!call(&unpack_transport).status.success());
    assert!(!staged_package.exists());
    assert!(download(usize::MAX).transport_complete);
    let mut wrong_unpack = unpack_transport;
    wrong_unpack[8] = &wrong;
    assert!(!call(&wrong_unpack).status.success());
    assert!(!staged_package.exists());
    let published = run(&unpack_transport);
    assert_eq!(published["scenes"], selected["scenes"]);
    assert_eq!(
        fs::read(staged_package.join("scene-set.json")).unwrap(),
        fs::read(selection.join("scene-set.json")).unwrap()
    );
    for name in [format!("{rev}.gbsc"), format!("{rev}.preview.gbsc")] {
        assert_eq!(
            fs::read(staged_package.join("scenes").join(&name)).unwrap(),
            fs::read(selection.join("scenes").join(name)).unwrap()
        );
    }
    assert_eq!(run(&unpack_transport), published);
    let victim = staged_package.join("scenes").join(format!("{rev}.gbsc"));
    let original = fs::read(&victim).unwrap();
    let mut damaged = original.clone();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(&victim, &damaged).unwrap();
    assert!(!call(&unpack_transport).status.success());
    assert_eq!(fs::read(&victim).unwrap(), damaged);
    fs::write(&victim, original).unwrap();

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
        staged_package.to_str().unwrap(),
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

    let host = bimv_bimopen::scene_input::HostSceneInput::from_plugin_queries(
        br#"[
            {"id":7,"uid":"01010101010101010101010101010101","category":"Walls","name":"West wall"},
            {"id":8,"uid":"02020202020202020202020202020202","category":"Walls","name":"East wall"}
        ]"#,
        br#"[
            {"id":7,"category":"Walls","material":"Brick","color":[1,0,0,1],"tris":[0,0,0,1,0,0,0,1,0]},
            {"id":8,"category":"Walls","material":"Brick","color":[1,0,0,1],"tris":[3,0,0,4,0,0,3,1,0]}
        ]"#,
        SceneLimits::default(),
        &mut cx,
    ).unwrap();
    let tile_limits = SceneLimits {
        max_objects: 1,
        ..SceneLimits::default()
    };
    let mut tile_descriptor = scene.0.clone();
    tile_descriptor.identity_coverage =
        bimv_core::adapter::scene::IdentityCoverage::RepresentationOnly;
    let before = fs::read_dir(inbox.path()).unwrap().count();
    let mut stage = |max_bytes| {
        host.stage_wire_tiles(
            tile_descriptor.clone(),
            Default::default(),
            inbox.path(),
            tile_limits,
            max_bytes,
            &mut cx,
        )
    };
    assert!(stage(1).is_err());
    assert_eq!(fs::read_dir(inbox.path()).unwrap().count(), before);
    let tile_digests = stage(1024 * 1024).unwrap();
    assert_eq!(tile_digests.len(), 2);
    assert_eq!(stage(1024 * 1024).unwrap(), tile_digests);
    let tile_digest = tile_digests[0];
    let tile = inbox.path().join(format!("{tile_digest}.gbsc"));
    let tile_bytes = fs::read(&tile).unwrap();
    let total_tile_bytes = tile_digests
        .iter()
        .map(|digest| {
            fs::metadata(inbox.path().join(format!("{digest}.gbsc")))
                .unwrap()
                .len() as usize
        })
        .sum::<usize>();
    let (mut child, mut client) = launch(true, Some((total_tile_bytes - 1, 120)));
    assert_eq!(
        client.scene_attachment_limits().unwrap().max_bytes,
        (total_tile_bytes - 1) as u64
    );
    assert_eq!(client.scene_attachment_limits().unwrap().max_seconds, 120);
    assert!(matches!(
        client.attach_scene_tiles(revision, &tile_digests),
        Err(ClientError::Remote {
            terminal: false,
            ..
        })
    ));
    assert_eq!(client.head().unwrap(), Some(other));
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
    assert!(!replica.join("scenes/spatial").join(&rev).exists());

    fs::write(&tile, b"wrong bytes").unwrap();
    let (mut child, mut client) = launch(true, Some((512 * 1024 * 1024, 120)));
    assert_eq!(
        client.scene_attachment_limits().unwrap().max_bytes,
        512 * 1024 * 1024
    );
    assert_eq!(
        client.scene_package_limits().unwrap().max_bytes,
        128 * 1024 * 1024
    );
    assert!(client.spatial_scene_attachment());
    assert!(matches!(
        client.attach_scene_tiles(revision, &tile_digests),
        Err(ClientError::Remote {
            terminal: false,
            ..
        })
    ));
    fs::write(&tile, &tile_bytes).unwrap();
    assert!(client.attach_scene_tiles(other, &tile_digests).is_err());
    let attached = client.attach_scene_tiles(revision, &tile_digests).unwrap();
    assert_eq!(attached.tile_count, 2);
    assert_eq!(attached.tile_bytes, total_tile_bytes);
    assert_eq!(
        client.attach_scene_tiles(revision, &tile_digests).unwrap(),
        attached
    );
    let archived = replica
        .join("scenes/spatial")
        .join(&rev)
        .join(format!("{tile_digest}.gbsc"));
    let mut damaged = tile_bytes.clone();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(&tile, &damaged).unwrap();
    assert!(matches!(
        client.attach_scene_tiles(revision, &tile_digests),
        Err(ClientError::Remote {
            terminal: false,
            ..
        })
    ));
    assert_eq!(fs::read(&archived).unwrap(), tile_bytes);
    fs::write(&tile, &tile_bytes).unwrap();
    fs::write(&archived, &damaged).unwrap();
    assert!(matches!(
        client.attach_scene_tiles(revision, &tile_digests),
        Err(ClientError::Remote {
            terminal: false,
            ..
        })
    ));
    assert_eq!(fs::read(&archived).unwrap(), damaged);
    fs::write(&archived, &tile_bytes).unwrap();
    assert_eq!(
        client.attach_scene_tiles(revision, &tile_digests).unwrap(),
        attached
    );
    assert_eq!(client.head().unwrap(), Some(other));
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
    fs::rename(replica.join("scenes/spatial"), replica.join("scene-tiles")).unwrap();

    let tile_package = directory.path().join("spatial-scene-package");
    let tile_package_text = tile_package.to_str().unwrap();
    let tile_set = run(&[
        "scene",
        "pack",
        replica_path,
        tile_package_text,
        "--revision",
        &rev,
    ]);
    assert_eq!(tile_set["version"], 2);
    assert_eq!(tile_set["spatial"]["tiles"], 2);
    let tile_index = tile_set["scene_index"].as_str().unwrap();
    let tile_prepared = directory.path().join("prepared-spatial-scenes");
    let tile_transfer = run(&[
        "exchange",
        "transfer",
        "prepare-scenes",
        tile_package_text,
        tile_prepared.to_str().unwrap(),
        "--expected-index",
        tile_index,
    ]);
    let tile_id = tile_transfer["transfer_id"].as_str().unwrap();
    let tile_carrier = tile_prepared.join("scene-set.bin");
    assert_eq!(&fs::read(&tile_carrier).unwrap()[..8], b"GBSCSET2");
    let spatial_outbox = tempfile::tempdir_in(directory.path()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(spatial_outbox.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut spatial_sender = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args([
            "serve-stdio",
            replica_path,
            "--project",
            &project.to_string(),
            "--scene-outbox",
        ])
        .arg(spatial_outbox.path())
        .args(["--edit-branch", "main"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut spatial_client = EditorClient::connect(
        spatial_sender.stdout.take().unwrap(),
        spatial_sender.stdin.take().unwrap(),
        target.clone(),
    )
    .unwrap();
    assert!(spatial_client.spatial_scene_packages());
    let published_spatial = spatial_client
        .publish_spatial_scene_transfer(revision)
        .unwrap();
    assert_eq!(published_spatial.transfer_id.to_string(), tile_id);
    assert_eq!(spatial_client.head().unwrap(), Some(other));
    spatial_client.shutdown().unwrap();
    assert!(spatial_sender.wait().unwrap().success());
    let tile_cache = tempfile::tempdir_in(directory.path()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tile_cache.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut tile_server = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(["exchange", "transfer", "serve"])
        .arg(&tile_carrier)
        .arg(tile_prepared.join("manifest.bin"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(
        Download::connect(
            tile_server.stdout.take().unwrap(),
            tile_server.stdin.take().unwrap(),
            tile_id.parse().unwrap(),
            Limits::default(),
        )
        .unwrap()
        .receive(tile_cache.path(), usize::MAX)
        .unwrap()
        .transport_complete
    );
    assert!(tile_server.wait().unwrap().success());
    let unpack_tiles = [
        "exchange",
        "transfer",
        "unpack-scenes",
        tile_cache.path().to_str().unwrap(),
        inbox.path().to_str().unwrap(),
        "--expected-manifest",
        tile_id,
        "--expected-index",
        tile_index,
    ];
    let rebuilt = run(&unpack_tiles);
    assert_eq!(rebuilt["spatial"], tile_set["spatial"]);
    assert_eq!(run(&unpack_tiles), rebuilt);
    let receiving_target = EditTarget {
        replica: Repository::open(&transfer_target)
            .unwrap()
            .physical_replica_id()
            .unwrap(),
        ..target.clone()
    };
    let mut spatial_receiver = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args([
            "serve-stdio",
            transfer_path,
            "--project",
            &project.to_string(),
            "--scene-inbox",
        ])
        .arg(inbox.path())
        .args(["--edit-branch", "main"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut spatial_client = EditorClient::connect(
        spatial_receiver.stdout.take().unwrap(),
        spatial_receiver.stdin.take().unwrap(),
        receiving_target,
    )
    .unwrap();
    let spatial_index = tile_index.parse().unwrap();
    assert!(spatial_client.import_scene_package(spatial_index).is_err());
    let imported = spatial_client
        .import_spatial_scene_package(spatial_index)
        .unwrap();
    assert_eq!(imported.version, 2);
    assert_eq!(imported.spatial.unwrap().tiles, 2);
    assert_eq!(imported.spatial_installed, Some(1));
    assert_eq!(
        spatial_client
            .import_spatial_scene_package(spatial_index)
            .unwrap()
            .spatial_installed,
        Some(0)
    );
    assert_eq!(spatial_client.head().unwrap(), Some(other));
    spatial_client.shutdown().unwrap();
    assert!(spatial_receiver.wait().unwrap().success());
    let imported_tile_set = inbox.path().join(tile_index);
    let unpack = [
        "scene",
        "unpack",
        transfer_path,
        imported_tile_set.to_str().unwrap(),
        "--expected-index",
        tile_set["scene_index"].as_str().unwrap(),
    ];
    assert_eq!(run(&unpack)["spatial_installed"], 0);
    let tile_filename = format!("{}.gbsc", ContentId::hash(&tile_bytes));
    let package_tile = tile_package
        .join("scenes/spatial")
        .join(&rev)
        .join(&tile_filename);
    assert_eq!(
        fs::read(
            transfer_target
                .join("scenes/spatial")
                .join(&rev)
                .join(tile_filename)
        )
        .unwrap(),
        tile_bytes
    );
    fs::write(package_tile, b"corrupt").unwrap();
    assert!(
        !call(&["scene", "unpack", source_path, tile_package_text])
            .status
            .success()
    );
    assert!(!source.join("scenes/spatial").exists());

    let spatial_package = directory.path().join("spatial-backup");
    let spatial_package_text = spatial_package.to_str().unwrap();
    let spatial_report = run(&[
        "backup",
        replica_path,
        spatial_package_text,
        "--include-scenes",
    ]);
    assert_eq!(spatial_report["snapshot"], report["snapshot"]);
    assert_eq!(spatial_report["spatial"]["sets"], 1);
    assert_eq!(spatial_report["spatial"]["tiles"], 2);
    let spatial_restore = directory.path().join("spatial-restore");
    assert_eq!(
        run(&[
            "restore",
            spatial_package_text,
            spatial_restore.to_str().unwrap(),
            "--expected-scene-index",
            spatial_report["scene_index"].as_str().unwrap()
        ]),
        spatial_report
    );
    let tile_name = format!("{}.gbsc", ContentId::hash(&tile_bytes));
    let spatial_path = std::path::Path::new("scenes/spatial").join(&rev);
    assert_eq!(
        fs::read(spatial_restore.join(&spatial_path).join(&tile_name)).unwrap(),
        tile_bytes
    );
    fs::write(
        spatial_package.join(&spatial_path).join(&tile_name),
        b"corrupt",
    )
    .unwrap();
    let rejected_spatial = directory.path().join("rejected-spatial-restore");
    assert!(
        !call(&[
            "restore",
            spatial_package_text,
            rejected_spatial.to_str().unwrap()
        ])
        .status
        .success()
    );
    assert!(!rejected_spatial.exists());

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
    let (mut child, mut client) = launch(true, None);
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
