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
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Output},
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
    assert_eq!(
        run(&["scene", "attach", replica_path, &rev, export]),
        available
    );
    assert_eq!(run(&["scene", "status", replica_path, &rev]), available);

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
}
