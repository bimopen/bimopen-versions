// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use gitb_core::adapter::{RecordAddress, RecordChange};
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
