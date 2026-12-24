// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Codec fidelity and hostile framing; decoded bytes remain untrusted data.
use super::*;

fn fixture() -> (NativeBatch, JournalPlan) {
    let changes = [
        RecordKey::Journal(u64::MAX),
        RecordKey::Family(u64::MAX - 1),
        RecordKey::Blob(vec![0, 255, 0]),
        RecordKey::View(u64::MAX),
        RecordKey::Type(u64::MAX),
        RecordKey::Element(u64::MAX),
        RecordKey::Meta("extension/雪\0".into()),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, key)| NativeRecordChange {
        key,
        expected_record: (index % 2 == 0).then_some(ContentId::from_bytes([19; 32])),
        replacement: match index % 3 {
            0 => None,
            1 => Some(Vec::new()),
            _ => Some(vec![0, 255, 128]),
        },
    })
    .collect();
    (
        NativeBatch {
            projection: PROJECTION,
            native_version: NATIVE_VERSION,
            project: ProjectId::from_bytes([1; 16]),
            branch: "model/local".into(),
            expected_head: ContentId::from_bytes([2; 32]),
            transaction: TransactionId::from_bytes([3; 16]),
            message: "Exact Unicode 雪\nmessage\0".into(),
            changes,
        },
        JournalPlan {
            branch: "save/lane".into(),
            intent_transaction: TransactionId::from_bytes([4; 16]),
            completion_transaction: TransactionId::from_bytes([5; 16]),
            consumer: [6; 16],
            generation: u64::MAX,
        },
    )
}
fn limits() -> JournalLimits {
    JournalLimits {
        max_envelope_bytes: 8192,
        max_staging_bytes: 1 << 20,
    }
}
fn row_start(batch: &NativeBatch, plan: &JournalPlan) -> usize {
    FIXED + batch.branch.len() + plan.branch.len() + batch.message.len()
}
fn minimal() -> (NativeBatch, JournalPlan) {
    let (mut batch, plan) = fixture();
    batch.changes = [1, 2]
        .into_iter()
        .map(|id| NativeRecordChange {
            key: RecordKey::Element(id),
            expected_record: None,
            replacement: None,
        })
        .collect();
    (batch, plan)
}
#[test]
fn canonical_original_batch_round_trip_preserves_every_namespace_and_optional_value() {
    let (batch, plan) = fixture();
    let model = ContentId::from_bytes([7; 32]);
    let bytes = encode(&batch, &plan, model, limits()).unwrap();
    assert_eq!(bytes.len(), encoded_len(&batch, &plan, limits()).unwrap());
    let decoded = decode(&bytes, limits()).unwrap();
    assert_eq!(decoded.model_request, model);
    assert_eq!(decoded.model_revision, None);
    assert_eq!(decoded.plan.branch, plan.branch);
    assert_eq!(decoded.plan.consumer, plan.consumer);
    assert_eq!(decoded.plan.generation, u64::MAX);
    assert_eq!(decoded.plan.intent_transaction, plan.intent_transaction);
    assert_eq!(
        decoded.plan.completion_transaction,
        plan.completion_transaction
    );
    assert_eq!(decoded.batch.project, batch.project);
    assert_eq!(decoded.batch.expected_head, batch.expected_head);
    assert_eq!(decoded.batch.transaction, batch.transaction);
    assert_eq!(decoded.batch.branch, batch.branch);
    assert_eq!(decoded.batch.message, batch.message);
    let mut expected: Vec<_> = batch.changes.iter().collect();
    expected.sort_unstable_by(|a, b| a.key.cmp(&b.key));
    for (actual, expected) in decoded.batch.changes.iter().zip(expected) {
        assert_eq!(actual.key, expected.key);
        assert_eq!(actual.expected_record, expected.expected_record);
        assert_eq!(actual.replacement, expected.replacement);
    }
    assert!(
        decoded
            .batch
            .changes
            .iter()
            .any(|v| v.replacement == Some(Vec::new()))
    );
    assert!(
        decoded
            .batch
            .changes
            .iter()
            .any(|v| v.replacement.is_none())
    );
    assert_eq!(
        encode(
            &decoded.batch,
            &decoded.plan,
            decoded.model_request,
            limits()
        )
        .unwrap(),
        bytes
    );
}
#[test]
fn fixed_completion_slot_and_exact_envelope_allowance_are_independent_of_model_id() {
    let (batch, plan) = fixture();
    let model = ContentId::from_bytes([7; 32]);
    let pending = encode(&batch, &plan, model, limits()).unwrap();
    let mut exact = limits();
    exact.max_envelope_bytes = pending.len() + 32;
    assert!(encode(&batch, &plan, model, exact).is_ok());
    let mut below = exact;
    below.max_envelope_bytes -= 1;
    assert!(matches!(
        encode(&batch, &plan, model, below),
        Err(Error::Limit(_))
    ));
    let mut completed = completion(&pending).unwrap();
    let revision = ContentId::from_bytes([0xa5; 32]);
    let at = completed.len() - 32;
    completed[at..].copy_from_slice(revision.as_bytes());
    let decoded = decode(&completed, exact).unwrap();
    assert_eq!(decoded.model_revision, Some(revision));
    assert_eq!(decoded.model_request, model);
    assert!(matches!(decode(&completed, below), Err(Error::Limit(_))));
    let mut restored = encode(&decoded.batch, &decoded.plan, model, exact).unwrap();
    restored[PHASE_OFFSET] = 1;
    restored.extend_from_slice(revision.as_bytes());
    assert_eq!(restored, completed);
}
#[test]
fn every_truncation_trailing_byte_and_future_profile_refuses() {
    let (batch, plan) = fixture();
    let pending = encode(&batch, &plan, ContentId::from_bytes([7; 32]), limits()).unwrap();
    for bytes in [pending.clone(), completion(&pending).unwrap()] {
        for n in 0..bytes.len() {
            assert!(decode(&bytes[..n], limits()).is_err(), "prefix {n}");
        }
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(decode(&trailing, limits()).is_err());
        for at in [0, PHASE_OFFSET, 9, 13] {
            let mut future = bytes.clone();
            future[at] = 255;
            assert!(decode(&future, limits()).is_err());
        }
    }
}
#[test]
fn duplicate_and_unsorted_raw_keys_unknown_flags_and_hostile_lengths_refuse() {
    let (mut batch, plan) = minimal();
    let bytes = encode(&batch, &plan, ContentId::from_bytes([7; 32]), limits()).unwrap();
    let start = row_start(&batch, &plan);
    // Numeric rows here have field length8 + key(tag+u64)9 + flags2 =19B.
    assert_eq!(bytes.len() - start, 38);
    for at in [start + 17, start + 18] {
        let mut bad = bytes.clone();
        bad[at] = 2;
        assert!(decode(&bad, limits()).is_err());
    }
    let mut duplicate = bytes.clone();
    duplicate[start + 19..start + 38].copy_from_slice(&bytes[start..start + 19]);
    assert!(decode(&duplicate, limits()).is_err());
    let mut unsorted = bytes.clone();
    unsorted[start..start + 19].copy_from_slice(&bytes[start + 19..start + 38]);
    unsorted[start + 19..start + 38].copy_from_slice(&bytes[start..start + 19]);
    assert!(decode(&unsorted, limits()).is_err());
    let mut length = bytes.clone();
    length[start..start + 8].copy_from_slice(&u64::MAX.to_be_bytes());
    assert!(decode(&length, limits()).is_err());
    let mut count = bytes.clone();
    count[start - 8..start].copy_from_slice(&u64::MAX.to_be_bytes());
    assert!(decode(&count, limits()).is_err());
    let mut tag = bytes;
    tag[start + 8] = 255;
    assert!(decode(&tag, limits()).is_err());
    batch.changes[1].key = RecordKey::Element(1);
    assert!(encode(&batch, &plan, ContentId::from_bytes([7; 32]), limits()).is_err());
}
#[test]
fn decoder_checks_complete_staging_and_utf8_before_owned_output() {
    let (batch, plan) = fixture();
    let bytes = encode(&batch, &plan, ContentId::from_bytes([7; 32]), limits()).unwrap();
    let exact =
        bytes.len() * 2 + batch.changes.len() * (size_of::<NativeRecordChange>() + 32) + 4096;
    let mut quota = limits();
    quota.max_staging_bytes = exact;
    assert!(decode(&bytes, quota).is_ok());
    quota.max_staging_bytes -= 1;
    assert!(matches!(decode(&bytes, quota), Err(Error::Limit(_))));
    let start = row_start(&batch, &plan);
    let mut utf8 = bytes.clone();
    utf8[start + 9] = 255;
    assert!(decode(&utf8, limits()).is_err());
    let mut impossible = limits();
    impossible.max_staging_bytes = 0;
    // The borrowed preflight also rejects a late trailing error; no provisional
    // owned batch is returned. This is not allocator instrumentation.
    let mut trailing = bytes;
    trailing.push(0);
    assert!(decode(&trailing, impossible).is_err());
}
#[test]
fn changed_original_model_context_cannot_mint_an_admitted_journal() {
    use crate::{
        AdapterLimits, NativeSnapshot,
        repository::session::{NativeEditSession, SessionLimits},
        repository::{ImportRequest, import_snapshot},
    };
    use bimv_core::Repository;
    let directory = tempfile::tempdir().unwrap();
    let mut repository = Repository::create(
        directory.path().join("repo"),
        ProjectId::from_bytes([81; 16]),
    )
    .unwrap();
    let snapshot = NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x80]),
            (RecordKey::Meta("extension".into()), vec![1]),
        ]
        .into(),
    };
    let base = import_snapshot(
        &mut repository,
        &snapshot,
        &ImportRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([1; 16]),
            expected_head: None,
            message: "Journal codec binding fixture".into(),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap();
    repository.create_branch("save/lane", None).unwrap();
    let session =
        NativeEditSession::open(&repository, "main".into(), base, SessionLimits::default())
            .unwrap();
    let make = || NativeBatch {
        projection: PROJECTION,
        native_version: NATIVE_VERSION,
        project: repository.project(),
        branch: "main".into(),
        expected_head: base,
        transaction: TransactionId::from_bytes([2; 16]),
        message: "Exact original message".into(),
        changes: vec![NativeRecordChange {
            key: RecordKey::Meta("extension".into()),
            expected_record: Some(
                session
                    .read_record(&RecordKey::Meta("extension".into()), 8)
                    .unwrap()
                    .unwrap()
                    .expected_record,
            ),
            replacement: Some(vec![2]),
        }],
    };
    let prepared = session.prepare(make()).unwrap();
    let plan = JournalPlan {
        branch: "save/lane".into(),
        intent_transaction: TransactionId::from_bytes([3; 16]),
        completion_transaction: TransactionId::from_bytes([4; 16]),
        consumer: [5; 16],
        generation: 6,
    };
    let before = session.pending().unwrap();
    let mut changed = make();
    changed.message.push('!');
    assert!(
        session
            .prepare_journal(&prepared, &changed, plan.clone(), JournalLimits::default())
            .is_err()
    );
    let mut changed = make();
    changed.changes[0].replacement = Some(vec![3]);
    assert!(
        session
            .prepare_journal(&prepared, &changed, plan, JournalLimits::default())
            .is_err()
    );
    assert_eq!(session.pending().unwrap(), before);
    assert_eq!(repository.head("main").unwrap(), Some(base));
    assert_eq!(repository.head("save/lane").unwrap(), None);
}
