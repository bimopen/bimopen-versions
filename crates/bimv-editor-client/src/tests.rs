// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use bimv_core::adapter::{RecordAddress, RecordChange};
use serde_json::{Value, json};
use std::io::Cursor;

fn target() -> EditTarget {
    EditTarget {
        project: ProjectId::from_bytes([1; 16]),
        replica: NodeId::from_bytes([2; 16]),
        branch: "main".into(),
    }
}

fn greeting(target: &EditTarget, maximum: usize) -> Value {
    json!({"version":1,"event":"ready","project":target.project,"replica":target.replica,
           "edit_branch":target.branch,"shared_admission":false,"limits":{"frame_bytes":maximum}})
}

fn frames(frames: &[Value]) -> Cursor<Vec<u8>> {
    let mut pipe = Vec::new();
    for value in frames {
        let body = serde_json::to_vec(value).unwrap();
        pipe.extend_from_slice(&(body.len() as u32).to_be_bytes());
        pipe.extend_from_slice(&body);
    }
    Cursor::new(pipe)
}

fn batch(target: &EditTarget) -> RecordBatch {
    RecordBatch {
        project: target.project,
        branch: target.branch.clone(),
        base: ContentId::hash(b"baseline"),
        declaration: ContentId::hash(b"declaration"),
        transaction: TransactionId::from_bytes([3; 16]),
        changes: vec![RecordChange {
            address: RecordAddress {
                namespace: b"elements".to_vec(),
                key: b"one".to_vec(),
            },
            expected_blob: None,
            value: Some(vec![255; 1024]),
        }],
        message: "Save fixture".into(),
    }
}

#[test]
fn a_foreign_greeting_is_refused_before_any_request() {
    let expected = target();
    for (field, value) in [
        ("project", json!(ProjectId::from_bytes([4; 16]))),
        ("replica", json!(NodeId::from_bytes([5; 16]))),
        ("edit_branch", json!("other")),
        ("shared_admission", json!(true)),
        ("version", json!(2)),
    ] {
        let mut frame = greeting(&expected, MAX_FRAME_BYTES);
        frame[field] = value;
        let mut output = Vec::new();
        assert!(matches!(
            EditorClient::connect(frames(&[frame]), &mut output, expected.clone()),
            Err(Error::Protocol(_))
        ));
        assert!(output.is_empty());
    }
}

#[test]
fn only_a_private_loopback_preview_url_is_accepted() {
    let target = target();
    let token = "ab".repeat(32);
    let local = format!("http://127.0.0.1:8080/#{token}");
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["web_preview_url"] = json!(local);
    let client =
        EditorClient::connect(frames(&[ready.clone()]), Vec::new(), target.clone()).unwrap();
    assert_eq!(client.web_preview_url(), Some(local.as_str()));

    for url in [
        format!("http://192.0.2.1:8080/#{token}"),
        format!("http://127.0.0.1:8080@192.0.2.1/#{token}"),
        format!("http://127.0.0.1:8080/?token={token}"),
        "http://127.0.0.1:8080/#invalid".into(),
    ] {
        ready["web_preview_url"] = json!(url);
        assert!(matches!(
            EditorClient::connect(frames(&[ready.clone()]), Vec::new(), target.clone()),
            Err(Error::Protocol(_))
        ));
    }
}

#[test]
fn the_scene_package_receipt_must_match_the_requested_index() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["scene_package_limits"] = json!({"max_bytes":4096,"max_seconds":3,"max_revisions":4});
    let index = ContentId::hash(b"scene index");
    let result = json!({
        "version":1,"project":target.project,"revisions":[ContentId::hash(b"revision")],
        "scene_index":index,"scenes":{"count":1,"bytes":256,"digest":ContentId::hash(b"scene set")},
        "installed":1,"already_present":0,
    });
    let accepted = json!({"version":1,"id":1,"ok":true,"result":result});
    let mut wrong = result;
    wrong["scene_index"] = json!(ContentId::hash(b"other index"));
    let rejected = json!({"version":1,"id":2,"ok":true,"result":wrong});
    let mut output = Vec::new();
    let mut client =
        EditorClient::connect(frames(&[ready, accepted, rejected]), &mut output, target).unwrap();
    assert_eq!(client.scene_package_limits().unwrap().max_revisions, 4);
    assert_eq!(client.import_scene_package(index).unwrap().installed, 1);
    assert!(matches!(
        client.import_scene_package(index),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
    let mut written = Cursor::new(output);
    assert_eq!(
        read_frame::<Value>(&mut written, MAX_FRAME_BYTES).unwrap(),
        json!({"version":1,"id":1,"request":{"op":"import_scene_package","expected_index":index}})
    );
}

#[test]
fn invalid_batch_input_writes_nothing_and_does_not_consume_a_request_id() {
    let target = target();
    let ready = greeting(&target, 512);
    let head = json!({"version":1,"id":1,"ok":true,"result":{"head":null}});
    let mut output = Vec::new();
    let mut client =
        EditorClient::connect(frames(&[ready, head]), &mut output, target.clone()).unwrap();
    let mut batch = batch(&target);
    batch.branch = "other".into();
    assert!(matches!(
        client.prepare_edit(&batch),
        Err(Error::Input("batch targets another project or branch"))
    ));
    batch.branch = target.branch;
    assert!(matches!(
        client.prepare_edit(&batch),
        Err(Error::Input("editor request exceeds frame size"))
    ));
    assert_eq!(client.head().unwrap(), None);
    let mut written = Cursor::new(output);
    let request: Value = read_frame(&mut written, 512).unwrap();
    assert_eq!(
        request,
        json!({"version":1,"id":1,"request":{"op":"head","branch":"main"}})
    );
    assert_eq!(written.position() as usize, written.get_ref().len());
}

#[test]
fn reference_event_receipt_binds_transfer_and_retained_event() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["ref_event_intake"] = json!(true);
    let transfer = ContentId::hash(b"manifest");
    let checksum = ContentId::hash(b"thin artifact");
    let snapshot = ContentId::hash(b"complete capsule");
    let event = ContentId::hash(b"selected event");
    let report = json!({
        "transfer": transfer,
        "checksum": checksum,
        "received": {
            "capsule": {
                "project": target.project, "snapshot": snapshot, "event": event,
                "transaction": TransactionId::from_bytes([82; 16]),
                "bytes": 128, "objects": 1, "receipts": 1
            },
            "objects_inserted": 0, "receipts_inserted": 0, "replayed": true
        }
    });
    let response = |result| json!({"version":1,"id":1,"ok":true,"result":result});
    let mut client = EditorClient::connect(
        frames(&[ready.clone(), response(report.clone())]),
        Vec::new(),
        target.clone(),
    )
    .unwrap();
    let accepted = client
        .import_cached_ref_event(transfer, checksum, event)
        .unwrap();
    assert_eq!(accepted.received.capsule.snapshot, snapshot);
    assert_ne!(accepted.checksum, snapshot);

    for pointer in [
        "/transfer",
        "/checksum",
        "/received/capsule/event",
        "/received/objects_inserted",
    ] {
        let mut wrong = report.clone();
        let value = wrong.pointer_mut(pointer).unwrap();
        *value = if value.is_number() {
            json!(1)
        } else {
            json!(snapshot)
        };
        let mut client = EditorClient::connect(
            frames(&[ready.clone(), response(wrong)]),
            Vec::new(),
            target.clone(),
        )
        .unwrap();
        assert!(matches!(
            client.import_cached_ref_event(transfer, checksum, event),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(client.head(), Err(Error::Closed)));
    }
}

#[test]
fn projection_export_checks_late_cancellation_receipt_and_progress() {
    let target = target();
    let revision = ContentId::hash(b"projection revision");
    let declaration = ContentId::hash(b"projection declaration");
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["background_projection_export"] = json!(true);
    let response = |id, mut result: Value| {
        result["job"] = json!(1);
        result["revision"] = json!(revision);
        json!({"version":1,"id":id,"ok":true,"result":result})
    };
    let start = response(1, json!({"state":"running","verified_records":0}));
    let cancelling = response(2, json!({"state":"cancelling","verified_records":2}));
    let result = json!({
        "state":"exported", "verified_records":2, "projection":{
            "revision":revision, "declaration":declaration, "file":format!("{revision}.bimvprj"),
            "bytes":200, "records":2, "checksum":ContentId::hash(b"stream"),
            "semantically_validated":false
        }
    });
    let connect = |end| {
        EditorClient::connect(
            frames(&[
                ready.clone(),
                start.clone(),
                cancelling.clone(),
                response(3, end),
            ]),
            Vec::new(),
            target.clone(),
        )
        .unwrap()
    };
    let mut client = connect(result.clone());
    let job = client
        .start_projection_export(revision, declaration)
        .unwrap();
    client.cancel_projection_export(job).unwrap();
    let progress = client.poll_projection_export(job).unwrap();
    assert_eq!(progress.verified_records, 2);
    assert!(matches!(progress.state, ProjectionExport::Exported { .. }));

    for (field, wrong) in [
        ("file", json!("../other")),
        ("declaration", json!(ContentId::hash(b"other declaration"))),
        ("records", json!(1)),
    ] {
        let mut bad = result.clone();
        bad["projection"][field] = wrong;
        let mut client = connect(bad);
        let job = client
            .start_projection_export(revision, declaration)
            .unwrap();
        client.cancel_projection_export(job).unwrap();
        assert!(matches!(
            client.poll_projection_export(job),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(client.head(), Err(Error::Closed)));
    }
}

#[test]
fn background_recovery_checks_progress_and_requires_an_explicit_result() {
    let target = target();
    let batch = batch(&target);
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["background_recover_edit"] = json!(true);
    let response = |id, mut result: Value| {
        result["job"] = json!(1);
        result["revision"] = json!(batch.base);
        json!({"version":1,"id":id,"ok":true,"result":result})
    };
    let start = response(1, json!({"state":"running","verified_records":0}));
    let checkpoint = response(2, json!({"state":"running","verified_records":1024}));
    for invalid in [
        json!({"state":"running","verified_records":3}),
        json!({"state":"recovered","verified_records":1024,"semantically_validated":false}),
        json!({"state":"recovered","verified_records":1024,
               "semantically_validated":true,"receipt":null}),
    ] {
        let mut client = EditorClient::connect(
            frames(&[
                ready.clone(),
                start.clone(),
                checkpoint.clone(),
                response(3, invalid),
            ]),
            Vec::new(),
            target.clone(),
        )
        .unwrap();
        let job = client.start_recover_edit(&batch).unwrap();
        assert!(matches!(client.poll_open_edit(job), Err(Error::Input(_))));
        assert_eq!(
            client.poll_recover_edit(job).unwrap(),
            EditRecoveryProgress {
                state: EditRecovery::Running,
                verified_records: 1024
            },
        );
        assert!(matches!(
            client.poll_recover_edit(job),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(client.head(), Err(Error::Closed)));
    }
    let mut client = EditorClient::connect(
        frames(&[
            ready,
            start,
            response(2, json!({"state":"cancelling","verified_records":1024})),
            response(3, json!({"state":"cancelled","verified_records":1024})),
        ]),
        Vec::new(),
        target,
    )
    .unwrap();
    let job = client.start_recover_edit(&batch).unwrap();
    client.cancel_recover_edit(job).unwrap();
    assert_eq!(
        client.poll_recover_edit(job).unwrap().state,
        EditRecovery::Cancelled,
    );
    assert!(matches!(
        client.poll_recover_edit(job),
        Err(Error::Input(_))
    ));
}

#[test]
fn only_an_explicit_recovery_miss_keeps_the_connection_usable() {
    let target = target();
    let ready = greeting(&target, MAX_FRAME_BYTES);
    let recovered = json!({"version":1,"id":1,"ok":true,"result":{
        "receipt":null,"semantically_validated":false}});
    let malformed = json!({"version":1,"id":2,"ok":true,"result":{
        "semantically_validated":false}});
    let input = frames(&[ready, recovered, malformed]);
    let mut client = EditorClient::connect(input, Vec::new(), target.clone()).unwrap();
    let batch = batch(&target);
    assert_eq!(client.recover_edit(&batch).unwrap().receipt, None);
    assert!(matches!(
        client.recover_edit(&batch),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn edit_acknowledgements_are_bound_to_the_prepared_batch_and_its_first_receipt() {
    let target = target();
    let batch = batch(&target);
    let revision = ContentId::hash(b"committed revision");
    let prepared = json!({"version":1,"id":1,"ok":true,"result":{"token":1}});
    let accepted = json!({"version":1,"id":2,"ok":true,"result":{
        "receipt":{"revision":revision,"durability":"local-durable","attribution":"unattributed-draft","replayed":false},
        "session":{"revision":revision,"declaration":batch.declaration,"records":1,"record_bytes":1024},
        "semantically_validated":false
    }});
    for (fields, value) in [
        (
            "/result/session/declaration",
            json!(ContentId::hash(b"other declaration")),
        ),
        ("/result/session/revision", json!(batch.base)),
        ("/result/receipt/durability", json!("shared-confirmed")),
        ("/result/receipt/attribution", json!("signed")),
        ("/result/receipt/revision", json!(batch.base)),
        ("/result/semantically_validated", json!(true)),
    ] {
        let mut rejected = accepted.clone();
        *rejected.pointer_mut(fields).unwrap() = value;
        let mut client = EditorClient::connect(
            frames(&[
                greeting(&target, MAX_FRAME_BYTES),
                prepared.clone(),
                rejected,
            ]),
            Vec::new(),
            target.clone(),
        )
        .unwrap();
        client.prepare_edit(&batch).unwrap();
        assert!(matches!(client.commit_edit(), Err(Error::Protocol(_))));
        assert!(matches!(client.head(), Err(Error::Closed)));
    }
    let mut replayed = accepted.clone();
    replayed["id"] = json!(3);
    replayed["result"]["receipt"]["replayed"] = json!(true);
    let mut wrong_receipt = replayed.clone();
    wrong_receipt["id"] = json!(4);
    wrong_receipt["result"]["receipt"]["revision"] = json!(ContentId::hash(b"wrong replay"));
    let mut client = EditorClient::connect(
        frames(&[
            greeting(&target, MAX_FRAME_BYTES),
            prepared,
            accepted,
            replayed,
            wrong_receipt,
        ]),
        Vec::new(),
        target,
    )
    .unwrap();
    client.prepare_edit(&batch).unwrap();
    assert_eq!(client.commit_edit().unwrap().receipt.revision, revision);
    assert!(client.commit_edit().unwrap().receipt.replayed);
    assert!(matches!(client.commit_edit(), Err(Error::Protocol(_))));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn recovery_never_accepts_a_fresh_or_semantically_validated_receipt() {
    let target = target();
    let batch = batch(&target);
    let receipt = json!({"revision":ContentId::hash(b"retained"),
        "durability":"local-durable","attribution":"unattributed-draft","replayed":true});
    for (replayed, validated) in [(true, false), (false, false), (true, true)] {
        let mut reply = json!({"version":1,"id":1,"ok":true,"result":{
            "receipt":receipt,"semantically_validated":validated}});
        reply["result"]["receipt"]["replayed"] = json!(replayed);
        let mut client = EditorClient::connect(
            frames(&[greeting(&target, MAX_FRAME_BYTES), reply]),
            Vec::new(),
            target.clone(),
        )
        .unwrap();
        let recovered = client.recover_edit(&batch);
        if replayed && !validated {
            assert!(recovered.unwrap().receipt.unwrap().replayed);
        } else {
            assert!(matches!(recovered, Err(Error::Protocol(_))));
            assert!(matches!(client.head(), Err(Error::Closed)));
        }
    }
}

#[test]
fn nonterminal_refusal_preserves_request_order_and_terminal_refusal_ends_it() {
    let target = target();
    let ready = greeting(&target, MAX_FRAME_BYTES);
    let refused = json!({"version":1,"id":1,"ok":false,"code":"head_changed","error":"branch moved","terminal":false});
    let accepted = json!({"version":1,"id":2,"ok":true,"result":{"head":null}});
    let terminal = json!({"version":1,"id":3,"ok":false,"code":"storage_quarantined","error":"quarantine","terminal":true});
    let mut client = EditorClient::connect(
        frames(&[ready, refused, accepted, terminal]),
        Vec::new(),
        target,
    )
    .unwrap();
    assert!(matches!(
        client.head(),
        Err(Error::Remote {
            terminal: false,
            ..
        })
    ));
    assert_eq!(client.head().unwrap(), None);
    assert!(matches!(
        client.head(),
        Err(Error::Remote { terminal: true, .. })
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn an_uncorrelated_or_oversized_response_ends_the_connection() {
    let target = target();
    let ready = greeting(&target, 512);
    let wrong = json!({"version":1,"id":2,"ok":true,"result":{"head":null}});
    let mut too_large = frames(std::slice::from_ref(&ready));
    too_large
        .get_mut()
        .extend_from_slice(&513_u32.to_be_bytes());
    for input in [frames(&[ready, wrong]), too_large] {
        let mut client = EditorClient::connect(input, Vec::new(), target.clone()).unwrap();
        assert!(matches!(client.head(), Err(Error::Protocol(_))));
        assert!(matches!(client.head(), Err(Error::Closed)));
    }
}

#[test]
fn value_pages_preserve_empty_rows_absence_and_the_exact_cursor() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["limits"]["value_page_rows"] = json!(3);
    ready["limits"]["value_page_bytes"] = json!(8);
    let revision = ContentId::hash(b"selected revision");
    let empty = ElementId::from_bytes([4; 16]);
    let missing = ElementId::from_bytes([5; 16]);
    let nonempty = ElementId::from_bytes([6; 16]);
    let first = json!({"version":1,"id":1,"ok":true,"result":{
        "revision":revision,"values":[
            {"element":empty,"blob":blob_id(b""),"value":[]},
            {"element":missing,"blob":null,"value":null}
        ],"next_index":2
    }});
    let last = json!({"version":1,"id":2,"ok":true,"result":{
        "revision":revision,"values":[
            {"element":nonempty,"blob":blob_id(&[255]),"value":[255]}
        ],"next_index":null
    }});
    let selected = [empty, missing, nonempty];
    let mut output = Vec::new();
    let mut client =
        EditorClient::connect(frames(&[ready, first, last]), &mut output, target).unwrap();
    let page = client.read_values(revision, &selected).unwrap();
    assert_eq!(page.values[0].value, Some(Vec::new()));
    assert_eq!(page.values[1].value, None);
    let remainder = &selected[page.next_index.unwrap()..];
    let last = client.read_values(revision, remainder).unwrap();
    assert_eq!(last.next_index, None);
    assert_eq!(last.values[0].value, Some(vec![255]));
    let mut output = Cursor::new(output);
    let first: Value = read_frame(&mut output, MAX_FRAME_BYTES).unwrap();
    let second: Value = read_frame(&mut output, MAX_FRAME_BYTES).unwrap();
    assert_eq!(
        first["request"],
        json!({"op":"read_values","revision":revision,"elements":selected})
    );
    assert_eq!(
        second["request"],
        json!({"op":"read_values","revision":revision,"elements":remainder})
    );
}

#[test]
fn malformed_value_pages_close_the_connection() {
    let target = target();
    let revision = ContentId::hash(b"selected revision");
    let element = ElementId::from_bytes([4; 16]);
    let good = json!({"revision":revision,"values":[{"element":element,"blob":blob_id(&[7]),"value":[7]}],"next_index":null});
    for (field, invalid) in [
        ("revision", json!(ContentId::hash(b"different revision"))),
        ("next_index", json!(0)),
        (
            "values",
            json!([{"element":element,"blob":blob_id(&[7]),"value":[8]}]),
        ),
        (
            "values",
            json!([{"element":ElementId::from_bytes([9;16]),"blob":null,"value":null}]),
        ),
        (
            "values",
            json!([{"element":element,"blob":blob_id(&[0,1]),"value":[0,1]}]),
        ),
    ] {
        let mut ready = greeting(&target, MAX_FRAME_BYTES);
        ready["limits"]["value_page_rows"] = json!(1);
        ready["limits"]["value_page_bytes"] = json!(1);
        let mut result = good.clone();
        result[field] = invalid;
        let reply = json!({"version":1,"id":1,"ok":true,"result":result});
        let mut client =
            EditorClient::connect(frames(&[ready, reply]), Vec::new(), target.clone()).unwrap();
        assert!(matches!(
            client.read_values(revision, &[element]),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(client.head(), Err(Error::Closed)));
    }
}

#[test]
fn overlay_selection_checks_order_and_repeated_changes() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["guarded_overlay_comparison"] = json!(true);
    ready["limits"]["overlay_selection_rows"] = json!(3);
    let before = ContentId::hash(b"before");
    let after = ContentId::hash(b"after");
    let declaration = ContentId::hash(b"adapter declaration");
    let changed = ElementId::from_bytes([4; 16]);
    let unchanged = ElementId::from_bytes([5; 16]);
    let selection = [changed, unchanged, changed];
    let row = json!({"element":changed,"before":null,"after":blob_id(b"")});
    let result = json!({"before":before,"after":after,"changes":[row.clone(),row.clone()]});
    let good = json!({"version":1,"id":1,"ok":true,"result":result});
    let bad = json!({"version":1,"id":2,"ok":true,"result":{
        "before":before,"after":after,"changes":[row]
    }});
    let mut client =
        EditorClient::connect(frames(&[ready, good, bad]), Vec::new(), target).unwrap();
    let result = client
        .compare_overlay_selection(before, after, declaration, &selection)
        .unwrap();
    assert_eq!(result.len(), 2);
    assert_eq!(result[0], result[1]);
    assert!(matches!(
        client.compare_overlay_selection(before, after, declaration, &selection),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn older_guarded_comparison_server_can_still_serve_other_requests() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["guarded_overlay_comparison"] = json!(true);
    let head = json!({"version":1,"id":1,"ok":true,"result":{"head":null}});
    let mut client = EditorClient::connect(frames(&[ready, head]), Vec::new(), target).unwrap();
    let id = ContentId::hash(b"revision");
    let selection = [ElementId::from_bytes([4; 16])];
    assert!(matches!(
        client.compare_overlay_selection(id, id, id, &selection),
        Err(Error::Input(_))
    ));
    assert_eq!(client.head().unwrap(), None);
}

#[test]
fn branches_page_and_fork_at_an_exact_head() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["received_branch_pages"] = json!(true);
    ready["branch_create"] = json!(true);
    ready["limits"]["branch_page_rows"] = json!(2);
    let revision = ContentId::hash(b"head");
    let received = json!({"version":1,"id":1,"ok":true,"result":{
        "branches":[{"name":"received/a","head":null,"kind":"received"},{"name":"received/b","head":revision,"kind":"received"}],
        "next_after":"received/b"
    }});
    let created = json!({"version":1,"id":2,"ok":true,"result":{
        "branch":{"name":"design","head":revision,"created":false}
    }});
    let bad = json!({"version":1,"id":3,"ok":true,"result":{
        "branches":[{"name":"received/b","head":revision,"kind":"received"}],
        "next_after":null
    }});
    let mut client =
        EditorClient::connect(frames(&[ready, received, created, bad]), Vec::new(), target)
            .unwrap();
    let page = client.received_branches(None, 2).unwrap();
    assert_eq!(page.branches[0].head, None);
    assert_eq!(page.branches[1].head, Some(revision));
    assert_eq!(
        client.create_branch("design", revision).unwrap().head,
        revision
    );
    assert!(matches!(
        client.received_branches(page.next_after.as_deref(), 2),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn branch_deletion_requires_permission_and_an_exact_acknowledgement() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    let mut legacy =
        EditorClient::connect(frames(&[ready.clone()]), Vec::new(), target.clone()).unwrap();
    assert!(!legacy.branch_deletion_available());
    assert!(matches!(
        legacy.delete_branch("draft", None),
        Err(Error::Input(_))
    ));
    assert!(legacy.output.is_empty());

    ready["branch_delete"] = json!(true);
    let removed = json!({"version":1,"id":1,"ok":true,"result":{
        "branch":{"name":"draft","deleted":true,"history_retained":true}
    }});
    let bad = json!({"version":1,"id":2,"ok":true,"result":{
        "branch":{"name":"empty","deleted":true,"history_retained":false}
    }});
    let mut client =
        EditorClient::connect(frames(&[ready, removed, bad]), Vec::new(), target).unwrap();
    let head = ContentId::hash(b"head");
    assert!(client.branch_deletion_available());
    client.delete_branch("draft", Some(head)).unwrap();
    assert!(matches!(
        client.delete_branch("empty", None),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));

    let mut output = Cursor::new(client.output);
    for expected in [json!(head), Value::Null] {
        let mut length = [0; 4];
        std::io::Read::read_exact(&mut output, &mut length).unwrap();
        let mut body = vec![0; u32::from_be_bytes(length) as usize];
        std::io::Read::read_exact(&mut output, &mut body).unwrap();
        let request: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(request["request"]["op"], "delete_branch");
        assert_eq!(request["request"].get("expected_head"), Some(&expected));
    }
}

#[test]
fn history_pins_the_tip_and_rejects_an_inconsistent_cursor() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["limits"]["history_page_rows"] = json!(2);
    let tip = ContentId::hash(b"current tip");
    let previous = ContentId::hash(b"previous");
    let transaction = TransactionId::from_bytes([7; 16]);
    let graph = json!({"revisions":2,"edges":1,"revision_bytes":256,"work":3,"peak_pending_work":1,"scratch_bytes":512});
    let first = json!({"version":1,"id":1,"ok":true,"result":{"history":{
        "tip":tip,"offset":0,"next_offset":1,"total_revisions":2,"graph_report":graph,
        "revisions":[{"revision":tip,"parents":[previous],"root":null,"transaction":transaction,"message":"Update model"}]
    }}});
    let invalid = json!({"version":1,"id":2,"ok":true,"result":{"history":{
        "tip":tip,"offset":1,"next_offset":2,"total_revisions":2,"graph_report":graph,
        "revisions":[{"revision":previous,"parents":[],"root":null,"transaction":transaction,"message":"Start model"}]
    }}});
    let mut client =
        EditorClient::connect(frames(&[ready, first, invalid]), Vec::new(), target).unwrap();
    let page = client.history(tip, 0, 1).unwrap();
    assert_eq!(page.revisions[0].parents, [previous]);
    assert!(matches!(
        client.history(tip, page.next_offset.unwrap(), 1),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn record_history_accepts_empty_progress_and_rejects_a_false_edge() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["limits"]["record_history_page_rows"] = json!(2);
    ready["limits"]["record_history_scan_revisions"] = json!(4);
    let tip = ContentId::hash(b"head");
    let element = ElementId::from_bytes([7; 16]);
    let first = json!({"version":1,"id":1,"ok":true,"result":{"record_history":{
        "tip":tip,"element":element,"offset":0,"next_offset":1,"total_revisions":2,
        "rows":[],"scanned":1,"revision_reads":2,"node_reads":2,"tree_steps":2
    }}});
    let bad = json!({"version":1,"id":2,"ok":true,"result":{"record_history":{
        "tip":tip,"element":element,"offset":1,"next_offset":null,"total_revisions":2,
        "rows":[{"revision":ContentId::hash(b"root"),"value":ContentId::hash(b"value"),
            "edges":[{"parent":null,"before":null,"change":"modified"}]}],
        "scanned":1,"revision_reads":1,"node_reads":1,"tree_steps":1
    }}});
    let mut client =
        EditorClient::connect(frames(&[ready, first, bad]), Vec::new(), target).unwrap();
    let page = client.record_history(tip, element, 0, 1, 1).unwrap();
    assert!(page.scan.rows.is_empty());
    assert!(matches!(
        client.record_history(tip, element, page.next_offset.unwrap(), 1, 1),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn guarded_comparison_pages_and_releases_the_worker() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["guarded_overlay_comparison"] = json!(true);
    ready["limits"]["compare_job_page_rows"] = json!(8);
    ready["limits"]["compare_job_changes"] = json!(64);
    let before = ContentId::hash(b"before");
    let after = ContentId::hash(b"after");
    let declaration = ContentId::hash(b"adapter");
    let element = ElementId::from_bytes([4; 16]);
    let response = |id, mut result: Value| {
        result["job"] = json!(1);
        result["before"] = json!(before);
        result["after"] = json!(after);
        json!({"version":1,"id":id,"ok":true,"result":result})
    };
    let started = response(1, json!({"state":"running"}));
    let pending = response(2, json!({"state":"running"}));
    let completed = response(
        3,
        json!({"state":"ready","page":{
            "total_changes":1,"offset":0,"next_offset":null,
            "changes":[{"element":element,"before":null,"after":blob_id(b"new")}]
        }}),
    );
    let discarded = json!({"version":1,"id":4,"ok":true,"result":{}});
    let mut output = Vec::new();
    let mut client = EditorClient::connect(
        frames(&[ready, started, pending, completed, discarded]),
        &mut output,
        target,
    )
    .unwrap();
    assert_eq!(
        client
            .start_comparison(before, after, Some(declaration))
            .unwrap()
            .job,
        1
    );
    assert_eq!(
        client.poll_comparison(0, 8).unwrap().state,
        ComparisonState::Running
    );
    let page = client.poll_comparison(0, 8).unwrap().page.unwrap();
    assert_eq!(page.changes[0].element, element);
    assert_eq!(page.next_offset, None);
    client.discard_comparison().unwrap();
    assert!(matches!(client.poll_comparison(0, 8), Err(Error::Input(_))));
    let mut output = Cursor::new(output);
    let request: Value = read_frame(&mut output, MAX_FRAME_BYTES).unwrap();
    assert_eq!(
        request["request"],
        json!({
            "op":"compare_overlay_start","before":before,"after":after,"declaration_id":declaration
        })
    );
}

#[test]
fn revision_declarations_are_checked_against_their_canonical_commitment() {
    use bimv_core::adapter::{
        AdapterDescriptor, Clock, IdentityKind, NeverCancelled, OperationLimits,
        ReconstructionKind, ReferenceCoverage,
    };
    struct TestClock;
    impl Clock for TestClock {
        fn now(&self) -> std::time::Duration {
            std::time::Duration::ZERO
        }
    }
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["revision_declarations"] = json!(true);
    let revision = ContentId::hash(b"version");
    let declaration = AdapterDeclaration {
        project: target.project,
        lineage: b"project".to_vec(),
        descriptor: AdapterDescriptor {
            adapter_id: "example".into(),
            implementation_version: "1".into(),
            contract_version: 1,
            projection_version: 1,
            payload_read_version: 1,
            payload_write_version: 1,
            identity: IdentityKind::PermanentBirth,
            identity_scheme: "example-element".into(),
            identity_version: 1,
            reconstruction: ReconstructionKind::ExactRecords,
            reference_schema: None,
            references: ReferenceCoverage::NotInspected,
            descriptions: false,
            incremental: true,
            candidate_validation: false,
            incremental_validation: false,
            field_merge_proposals: false,
        },
    };
    let mut cx =
        OperationContext::new(OperationLimits::default(), &TestClock, &NeverCancelled).unwrap();
    let id = ContentId::hash(&codec::encode_declaration(&declaration, &mut cx).unwrap());
    let reply = |request_id, declaration_id| {
        json!({"version":1,"id":request_id,"ok":true,"result":{
            "revision":revision,"declaration_id":declaration_id,"declaration":declaration
        }})
    };
    let missing = json!({"version":1,"id":1,"ok":true,"result":{
        "revision":revision,"declaration_id":null,"declaration":null
    }});
    let mut client = EditorClient::connect(
        frames(&[ready, missing, reply(2, id), reply(3, revision)]),
        Vec::new(),
        target,
    )
    .unwrap();
    assert_eq!(
        client.revision_declaration(revision, &mut cx).unwrap(),
        None
    );
    assert_eq!(
        client.revision_declaration(revision, &mut cx).unwrap(),
        Some(RevisionDeclaration { id, declaration })
    );
    assert!(matches!(
        client.revision_declaration(revision, &mut cx),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn synchronous_cached_delta_pages_negotiate_and_validate_cursors() {
    let target = target();
    let mut hello = greeting(&target, MAX_FRAME_BYTES);
    let mut legacy = EditorClient::connect(
        frames(std::slice::from_ref(&hello)),
        Vec::new(),
        target.clone(),
    )
    .unwrap();
    assert!(!legacy.cached_delta_pages_available());
    assert!(matches!(
        legacy.cached_deltas(None, 1),
        Err(Error::Input(_))
    ));
    assert!(legacy.output.is_empty());

    hello["cached_delta_pages"] = json!(true);
    let transfer = ContentId::hash(b"cached transfer");
    let reply = |id| {
        json!({"version":1,"id":id,"ok":true,"result":{"cache":{
            "transfers":[{"id":transfer,"project":target.project,"checksum":transfer,"delta_head":transfer,
            "total_bytes":30,"total_chunks":3,"retained_chunks":3,"missing_chunks":0,
            "transport_complete":true,"assembly_present":false,"assembly_verified":false}],
            "next": null,"omitted_pending_transfer":null,"pending_maintenance":false
        }}})
    };
    let mut client =
        EditorClient::connect(frames(&[hello, reply(1), reply(2)]), Vec::new(), target).unwrap();
    assert!(client.cached_delta_pages_available());
    assert!(!client.background_cached_delta_pages());
    let cache = client.cached_deltas(None, 1).unwrap();
    assert_eq!(cache.transfers[0].id, transfer);
    assert!(cache.transfers[0].transport_complete);
    assert!(matches!(
        client.cached_deltas(Some(transfer), 1),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn cached_delta_job_checks_capability_and_project() {
    let target = target();
    let hello = greeting(&target, MAX_FRAME_BYTES);
    let mut legacy = EditorClient::connect(
        frames(std::slice::from_ref(&hello)),
        Vec::new(),
        target.clone(),
    )
    .unwrap();
    assert!(!legacy.background_cached_delta_pages());
    assert!(matches!(
        legacy.start_cached_delta_page(None, 1),
        Err(Error::Input(_))
    ));
    assert!(legacy.output.is_empty());

    let mut hello = hello;
    hello["background_cached_delta_pages"] = json!(true);
    for project in [target.project, ProjectId::from_bytes([9; 16])] {
        let delta = ContentId::hash(b"delta");
        let reply = |id, result| json!({"version":1,"id":id,"ok":true,"result":result});
        let mut client = EditorClient::connect(frames(&[
            hello.clone(),
            reply(1, json!({"job":1,"state":"running"})),
            reply(2, json!({"job":1,"state":"ready","cache":{
                "transfers":[{"id":delta,"project":project,"checksum":delta,"delta_head":delta,
                "total_bytes":30,"total_chunks":3,"retained_chunks":1,"missing_chunks":2,
                "transport_complete":false,"assembly_present":false,"assembly_verified":false}],
                "next":delta,"omitted_pending_transfer":null,"pending_maintenance":false
            }})),
        ]), Vec::new(), target.clone()).unwrap();
        let job = client.start_cached_delta_page(None, 1).unwrap();
        if project == target.project {
            let CachedDeltaStatus::Ready { cache } = client.cached_delta_status(job).unwrap()
            else {
                panic!("expected cache page");
            };
            assert_eq!(cache.next, Some(delta));
            assert_eq!(cache.transfers[0].missing_chunks, 2);
        } else {
            assert!(matches!(
                client.cached_delta_status(job),
                Err(Error::Protocol(_))
            ));
        }
    }
}

#[test]
fn cached_delta_cancellation_negotiates_and_tracks_the_current_job() {
    let target = target();
    let mut hello = greeting(&target, MAX_FRAME_BYTES);
    hello["background_cached_delta_pages"] = json!(true);
    let response = |id, job, state| {
        json!({"version":1,"id":id,"ok":true,"result":{
            "job":job,"state":state
        }})
    };
    let started = response(1, 1, "running");
    let mut old = EditorClient::connect(
        frames(&[hello.clone(), started.clone()]),
        Vec::new(),
        target.clone(),
    )
    .unwrap();
    let job = old.start_cached_delta_page(None, 1).unwrap();
    assert!(matches!(
        old.cancel_cached_delta_page(job),
        Err(Error::Input(_))
    ));

    hello["cancel_cached_delta_pages"] = json!(true);
    let mut client = EditorClient::connect(
        frames(&[
            hello,
            started,
            response(2, 1, "cancelling"),
            response(3, 1, "cancelled"),
        ]),
        Vec::new(),
        target,
    )
    .unwrap();
    assert!(client.cached_delta_cancellation_available());
    let job = client.start_cached_delta_page(None, 1).unwrap();
    assert_eq!(
        client.cancel_cached_delta_page(job).unwrap(),
        CachedDeltaStatus::Cancelling
    );
    assert_eq!(
        client.cached_delta_status(job).unwrap(),
        CachedDeltaStatus::Cancelled
    );
}

#[test]
fn explicit_integration_base_requires_capability_and_exact_reply() {
    let target = target();
    let mut hello = greeting(&target, MAX_FRAME_BYTES);
    hello["structured_integration"] = json!(true);
    hello["local_branch_integration"] = json!(true);
    let operation = bimv_core::WorkflowOperationId::from_bytes([61; 16]);
    let transaction = TransactionId::from_bytes([62; 16]);
    let endpoints = IntegrationEndpoints {
        base: ContentId::hash(b"agreed base"),
        ours: ContentId::hash(b"working tip"),
        theirs: ContentId::hash(b"other tip"),
    };
    let mut old = EditorClient::connect(
        frames(std::slice::from_ref(&hello)),
        Vec::new(),
        target.clone(),
    )
    .unwrap();
    assert!(!old.explicit_integration_base_available());
    assert!(matches!(
        old.start_local_integration_with_base("topic", operation, endpoints, transaction),
        Err(Error::Input(_))
    ));
    assert!(old.output.is_empty());
    hello["explicit_integration_base"] = json!(true);
    let genesis = ContentId::hash(b"workspace genesis");
    let reply = json!({"version":1,"id":1,"ok":true,"result":{
        "integration":{"genesis":genesis,"checkpoint":genesis,
                       "workspace_branch":format!("workflow/editor/{operation}"),"base":endpoints.ours},
        "edit_session_closed":false
    }});
    let mut client = EditorClient::connect(frames(&[hello, reply]), Vec::new(), target).unwrap();
    assert!(client.explicit_integration_base_available());
    assert!(matches!(
        client.start_local_integration_with_base("topic", operation, endpoints, transaction),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn merge_bases_rejects_an_inconsistent_cursor() {
    let target = target();
    let mut hello = greeting(&target, MAX_FRAME_BYTES);
    let left = ContentId::hash(b"left");
    let right = ContentId::hash(b"right");
    let base = ContentId::hash(b"base");
    let mut old =
        EditorClient::connect(frames(&[hello.clone()]), Vec::new(), target.clone()).unwrap();
    assert!(!old.merge_bases_available());
    assert!(matches!(
        old.merge_bases(left, right, None, 1),
        Err(Error::Input(_))
    ));
    assert!(old.output.is_empty());
    hello["merge_bases"] = json!(true);
    let make_reply = |id, cursor| {
        json!({"version":1,"id":id,"ok":true,"result":{
            "left":left,"right":right,"total_bases":2,"bases":[base],"next_after":cursor,
            "graph_report":{"revisions":4,"edges":4,"revision_bytes":256,"work":12,"peak_pending_work":2,"scratch_bytes":512}
        }})
    };
    let mut client = EditorClient::connect(
        frames(&[hello, make_reply(1, base), make_reply(2, right)]),
        Vec::new(),
        target,
    )
    .unwrap();
    let page = client.merge_bases(left, right, None, 1).unwrap();
    assert_eq!(page.next_after, Some(base));
    assert!(matches!(
        client.merge_bases(left, right, page.next_after, 1),
        Err(Error::Protocol(_))
    ));
    assert!(matches!(client.head(), Err(Error::Closed)));
}

#[test]
fn edit_open_progress_is_optional_but_cannot_regress_or_mismatch_completion() {
    let target = target();
    let revision = ContentId::hash(b"opening baseline");
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["background_open_edit"] = json!(true);
    let response = |id, mut result: Value| {
        result["job"] = json!(1);
        result["revision"] = json!(revision);
        json!({"version":1,"id":id,"ok":true,"result":result})
    };
    let start = response(1, json!({"state":"running"}));
    let opened = json!({
        "state":"opened",
        "session":{"revision":revision,"declaration":ContentId::hash(b"declaration"),
                   "records":2048,"record_bytes":65536}
    });
    let mut old = EditorClient::connect(
        frames(&[ready.clone(), start.clone(), response(2, opened.clone())]),
        Vec::new(),
        target.clone(),
    )
    .unwrap();
    let job = old.start_open_edit(revision).unwrap();
    let progress = old.poll_open_edit_progress(job).unwrap();
    assert_eq!(progress.verified_records, None);
    assert!(matches!(progress.state, EditOpening::Opened { .. }));

    let mut wrong_total = opened;
    wrong_total["verified_records"] = json!(1536);
    for invalid in [json!({"state":"running","verified_records":3}), wrong_total] {
        let checkpoint = response(2, json!({"state":"running","verified_records":1024}));
        let mut client = EditorClient::connect(
            frames(&[
                ready.clone(),
                start.clone(),
                checkpoint,
                response(3, invalid),
            ]),
            Vec::new(),
            target.clone(),
        )
        .unwrap();
        let job = client.start_open_edit(revision).unwrap();
        assert_eq!(
            client
                .poll_open_edit_progress(job)
                .unwrap()
                .verified_records,
            Some(1024)
        );
        assert!(matches!(
            client.poll_open_edit_progress(job),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(client.head(), Err(Error::Closed)));
    }
}

#[test]
fn replay_discovery_refuses_a_mismatched_source_branch() {
    let target = target();
    let mut ready = greeting(&target, MAX_FRAME_BYTES);
    ready["replay_workspace_pages"] = json!(true);
    let operation = bimv_core::WorkflowOperationId::from_bytes([1; 16]);
    let revision = ContentId::hash(b"revision");
    let row = json!({
        "kind": "linear-replay",
        "workspace_branch": format!("workflow/editor-replay/{operation}"),
        "model_branch": format!("workflow/candidate/{operation}"),
        "genesis": revision, "checkpoint": revision,
        "state": {"phase": "ready", "next_index": 1, "mapped_tip": revision, "mapping_digest": revision},
    });
    for source in [None, Some("main"), Some("other")] {
        let mut row = row.clone();
        if let Some(source) = source {
            row["source_branch"] = json!(source);
        }
        let reply =
            json!({"version":1,"id":1,"ok":true,"result":{"workspaces":[row],"next_after":null}});
        let mut client =
            EditorClient::connect(frames(&[ready.clone(), reply]), Vec::new(), target.clone())
                .unwrap();
        let page = client.replay_workspaces(None, 1);
        if source == Some("other") {
            assert!(matches!(
                page,
                Err(Error::Protocol("invalid replay workspace row"))
            ));
        } else {
            assert_eq!(page.unwrap().workspaces[0].source_branch.as_deref(), source);
        }
    }
}
